// Copyright 2022 The AccessKit Authors. All rights reserved.
// Licensed under the Apache License, Version 2.0 (found in
// the LICENSE-APACHE file) or the MIT license (found in
// the LICENSE-MIT file), at your option.

// Derived from Chromium's accessibility abstraction.
// Copyright 2021 The Chromium Authors. All rights reserved.
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.

#![allow(non_upper_case_globals)]

use accesskit::{
    Action, ActionData, ActionRequest, AriaCurrent, HasPopup, Live, NodeId, Orientation, Point,
    Role, ScrollUnit, SortDirection, TextSelection, Toggled, TreeId,
};
use accesskit_consumer::{FilterResult, FullNodeId, NodeRef, Tree, TreeState};
use std::{
    fmt::Write,
    sync::{Arc, Weak, atomic::Ordering},
};
use windows::{
    Win32::{
        Foundation::*,
        System::{Com::*, Variant::*},
        UI::Accessibility::*,
    },
    core::*,
};

use crate::{
    context::{Context, PartialScrollOffset},
    filters::{filter, filter_with_root_exception},
    long_text::{Text, byte_at_point, long_text},
    text::PlatformRange as PlatformTextRange,
    util::*,
};

const RUNTIME_ID_SIZE: usize = 5;

fn runtime_id_from_node_id(id: FullNodeId) -> [i32; RUNTIME_ID_SIZE] {
    static_assertions::assert_eq_size!(FullNodeId, u128);
    let id: u128 = id.into();
    [
        UiaAppendRuntimeId as _,
        ((id >> 96) & 0xFFFFFFFF) as _,
        ((id >> 64) & 0xFFFFFFFF) as _,
        ((id >> 32) & 0xFFFFFFFF) as _,
        (id & 0xFFFFFFFF) as _,
    ]
}

pub(crate) struct NodeWrapper<'a> {
    pub(crate) node: &'a NodeRef<'a>,
    pub(crate) string_buffer: &'a mut Vec<u16>,
}

impl NodeWrapper<'_> {
    fn control_type(&self) -> UIA_CONTROLTYPE_ID {
        let role = self.node.role();
        // TODO: Handle special cases. (#14)
        match role {
            Role::Unknown => UIA_CustomControlTypeId,
            Role::TextRun => UIA_CustomControlTypeId,
            Role::Cell | Role::GridCell => UIA_DataItemControlTypeId,
            Role::Label => UIA_TextControlTypeId,
            Role::Image => UIA_ImageControlTypeId,
            Role::Link => UIA_HyperlinkControlTypeId,
            Role::Row => UIA_DataItemControlTypeId,
            Role::ListItem => UIA_ListItemControlTypeId,
            Role::ListMarker => UIA_GroupControlTypeId,
            Role::TreeItem => UIA_TreeItemControlTypeId,
            Role::ListBoxOption => UIA_ListItemControlTypeId,
            Role::MenuItem => UIA_MenuItemControlTypeId,
            Role::MenuListOption => UIA_ListItemControlTypeId,
            Role::Paragraph => UIA_GroupControlTypeId,
            Role::GenericContainer => UIA_GroupControlTypeId,
            Role::CheckBox => UIA_CheckBoxControlTypeId,
            Role::RadioButton => UIA_RadioButtonControlTypeId,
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
            Role::Button | Role::DefaultButton => UIA_ButtonControlTypeId,
            Role::Pane => UIA_PaneControlTypeId,
            Role::RowHeader => UIA_DataItemControlTypeId,
            Role::ColumnHeader => UIA_DataItemControlTypeId,
            Role::RowGroup => UIA_GroupControlTypeId,
            Role::List => UIA_ListControlTypeId,
            Role::Table => UIA_TableControlTypeId,
            Role::LayoutTableCell => UIA_DataItemControlTypeId,
            Role::LayoutTableRow => UIA_DataItemControlTypeId,
            Role::LayoutTable => UIA_TableControlTypeId,
            Role::Switch => UIA_ButtonControlTypeId,
            Role::Menu => UIA_MenuControlTypeId,
            Role::Abbr => UIA_TextControlTypeId,
            Role::Alert => UIA_TextControlTypeId,
            Role::AlertDialog => {
                // Documentation suggests the use of UIA_PaneControlTypeId,
                // but Chromium's implementation uses UIA_WindowControlTypeId
                // instead.
                UIA_WindowControlTypeId
            }
            Role::Application => UIA_PaneControlTypeId,
            Role::Article => UIA_GroupControlTypeId,
            Role::Audio => UIA_GroupControlTypeId,
            Role::Banner => UIA_GroupControlTypeId,
            Role::Blockquote => UIA_GroupControlTypeId,
            Role::Canvas => UIA_ImageControlTypeId,
            Role::Caption => UIA_TextControlTypeId,
            Role::Caret => UIA_GroupControlTypeId,
            Role::Code => UIA_TextControlTypeId,
            Role::ColorWell => UIA_ButtonControlTypeId,
            Role::ComboBox | Role::EditableComboBox => UIA_ComboBoxControlTypeId,
            Role::Complementary => UIA_GroupControlTypeId,
            Role::Comment => UIA_GroupControlTypeId,
            Role::ContentDeletion => UIA_GroupControlTypeId,
            Role::ContentInsertion => UIA_GroupControlTypeId,
            Role::ContentInfo => UIA_GroupControlTypeId,
            Role::Definition => UIA_GroupControlTypeId,
            Role::DescriptionList => UIA_ListControlTypeId,
            Role::Details => UIA_GroupControlTypeId,
            Role::Dialog => {
                // Documentation suggests the use of UIA_PaneControlTypeId,
                // but Chromium's implementation uses UIA_WindowControlTypeId
                // instead.
                UIA_WindowControlTypeId
            }
            Role::DisclosureTriangle => UIA_ButtonControlTypeId,
            Role::Document | Role::Terminal => UIA_DocumentControlTypeId,
            Role::EmbeddedObject => UIA_PaneControlTypeId,
            Role::Emphasis => UIA_TextControlTypeId,
            Role::Feed => UIA_GroupControlTypeId,
            Role::FigureCaption => UIA_TextControlTypeId,
            Role::Figure => UIA_GroupControlTypeId,
            Role::Footer => UIA_GroupControlTypeId,
            Role::Form => UIA_GroupControlTypeId,
            Role::Grid => UIA_DataGridControlTypeId,
            Role::Group => UIA_GroupControlTypeId,
            Role::Header => UIA_GroupControlTypeId,
            Role::Heading => UIA_TextControlTypeId,
            Role::Iframe => UIA_DocumentControlTypeId,
            Role::IframePresentational => UIA_GroupControlTypeId,
            Role::ImeCandidate => UIA_PaneControlTypeId,
            Role::Keyboard => UIA_PaneControlTypeId,
            Role::Legend => UIA_TextControlTypeId,
            Role::LineBreak => UIA_TextControlTypeId,
            Role::ListBox => UIA_ListControlTypeId,
            Role::Log => UIA_GroupControlTypeId,
            Role::Main => UIA_GroupControlTypeId,
            Role::Mark => UIA_TextControlTypeId,
            Role::Marquee => UIA_TextControlTypeId,
            Role::Math => UIA_GroupControlTypeId,
            Role::MenuBar => UIA_MenuBarControlTypeId,
            Role::MenuItemCheckBox => UIA_CheckBoxControlTypeId,
            Role::MenuItemRadio => UIA_RadioButtonControlTypeId,
            Role::MenuListPopup => UIA_ListControlTypeId,
            Role::Meter => UIA_ProgressBarControlTypeId,
            Role::Navigation => UIA_GroupControlTypeId,
            Role::Note => UIA_GroupControlTypeId,
            Role::PluginObject => UIA_GroupControlTypeId,
            Role::ProgressIndicator => UIA_ProgressBarControlTypeId,
            Role::RadioGroup => UIA_GroupControlTypeId,
            Role::Region => UIA_GroupControlTypeId,
            Role::RootWebArea => UIA_DocumentControlTypeId,
            Role::Ruby => UIA_GroupControlTypeId,
            Role::RubyAnnotation => {
                // Generally exposed as description on <ruby> (Role::Ruby)
                // element, not as its own object in the tree.
                // However, it's possible to make a RubyAnnotation element
                // show up in the AX tree, for example by adding tabindex="0"
                // to the source <rp> or <rt> element or making the source element
                // the target of an aria-owns. Therefore, browser side needs to
                // gracefully handle it if it actually shows up in the tree.
                UIA_TextControlTypeId
            }
            Role::ScrollBar => UIA_ScrollBarControlTypeId,
            Role::ScrollView => UIA_PaneControlTypeId,
            Role::Search => UIA_GroupControlTypeId,
            Role::Section => UIA_GroupControlTypeId,
            Role::SectionFooter => UIA_GroupControlTypeId,
            Role::SectionHeader => UIA_GroupControlTypeId,
            Role::Slider => UIA_SliderControlTypeId,
            Role::SpinButton => UIA_SpinnerControlTypeId,
            Role::Splitter => UIA_SeparatorControlTypeId,
            Role::Status => UIA_StatusBarControlTypeId,
            Role::Strong => UIA_TextControlTypeId,
            Role::Suggestion => UIA_GroupControlTypeId,
            Role::SvgRoot => UIA_ImageControlTypeId,
            Role::Tab => UIA_TabItemControlTypeId,
            Role::TabList => UIA_TabControlTypeId,
            Role::TabPanel => UIA_PaneControlTypeId,
            Role::Term => UIA_ListItemControlTypeId,
            Role::Time => UIA_TextControlTypeId,
            Role::Timer => UIA_PaneControlTypeId,
            Role::TitleBar => UIA_PaneControlTypeId,
            Role::Toolbar => UIA_ToolBarControlTypeId,
            Role::Tooltip => UIA_ToolTipControlTypeId,
            Role::Tree => UIA_TreeControlTypeId,
            Role::TreeGrid => UIA_DataGridControlTypeId,
            Role::Video => UIA_GroupControlTypeId,
            Role::WebView => UIA_DocumentControlTypeId,
            Role::Window => {
                // TODO: determine whether to use Window or Pane.
                // It may be good to use Pane for nested windows,
                // as Chromium does. (#14)
                UIA_WindowControlTypeId
            }
            Role::PdfActionableHighlight => UIA_CustomControlTypeId,
            Role::PdfRoot => UIA_DocumentControlTypeId,
            Role::GraphicsDocument => UIA_DocumentControlTypeId,
            Role::GraphicsObject => UIA_PaneControlTypeId,
            Role::GraphicsSymbol => UIA_ImageControlTypeId,
            Role::DocAbstract => UIA_GroupControlTypeId,
            Role::DocAcknowledgements => UIA_GroupControlTypeId,
            Role::DocAfterword => UIA_GroupControlTypeId,
            Role::DocAppendix => UIA_GroupControlTypeId,
            Role::DocBackLink => UIA_HyperlinkControlTypeId,
            Role::DocBiblioEntry => UIA_ListItemControlTypeId,
            Role::DocBibliography => UIA_GroupControlTypeId,
            Role::DocBiblioRef => UIA_HyperlinkControlTypeId,
            Role::DocChapter => UIA_GroupControlTypeId,
            Role::DocColophon => UIA_GroupControlTypeId,
            Role::DocConclusion => UIA_GroupControlTypeId,
            Role::DocCover => UIA_ImageControlTypeId,
            Role::DocCredit => UIA_GroupControlTypeId,
            Role::DocCredits => UIA_GroupControlTypeId,
            Role::DocDedication => UIA_GroupControlTypeId,
            Role::DocEndnote => UIA_ListItemControlTypeId,
            Role::DocEndnotes => UIA_GroupControlTypeId,
            Role::DocEpigraph => UIA_GroupControlTypeId,
            Role::DocEpilogue => UIA_GroupControlTypeId,
            Role::DocErrata => UIA_GroupControlTypeId,
            Role::DocExample => UIA_GroupControlTypeId,
            Role::DocFootnote => UIA_ListItemControlTypeId,
            Role::DocForeword => UIA_GroupControlTypeId,
            Role::DocGlossary => UIA_GroupControlTypeId,
            Role::DocGlossRef => UIA_HyperlinkControlTypeId,
            Role::DocIndex => UIA_GroupControlTypeId,
            Role::DocIntroduction => UIA_GroupControlTypeId,
            Role::DocNoteRef => UIA_HyperlinkControlTypeId,
            Role::DocNotice => UIA_GroupControlTypeId,
            Role::DocPageBreak => UIA_SeparatorControlTypeId,
            Role::DocPageFooter => UIA_GroupControlTypeId,
            Role::DocPageHeader => UIA_GroupControlTypeId,
            Role::DocPageList => UIA_GroupControlTypeId,
            Role::DocPart => UIA_GroupControlTypeId,
            Role::DocPreface => UIA_GroupControlTypeId,
            Role::DocPrologue => UIA_GroupControlTypeId,
            Role::DocPullquote => UIA_GroupControlTypeId,
            Role::DocQna => UIA_GroupControlTypeId,
            Role::DocSubtitle => UIA_GroupControlTypeId,
            Role::DocTip => UIA_GroupControlTypeId,
            Role::DocToc => UIA_GroupControlTypeId,
            Role::ListGrid => UIA_DataGridControlTypeId,
        }
    }

    fn localized_control_type(&mut self) -> Option<StrWrapper<'_>> {
        self.node
            .role_description()
            .map(|s| StrWrapper::new(s, self.string_buffer))
    }

    fn aria_role(&mut self) -> Option<StrWrapper<'_>> {
        match self.node.role() {
            Role::Alert => Some("alert"),
            Role::AlertDialog => Some("alertdialog"),
            Role::Application => Some("application"),
            Role::Article => Some("article"),
            Role::Banner | Role::Header => Some("banner"),
            Role::Button | Role::DefaultButton => Some("button"),
            Role::Blockquote => Some("blockquote"),
            Role::Caption | Role::FigureCaption => Some("caption"),
            Role::Cell => Some("cell"),
            Role::CheckBox => Some("checkbox"),
            Role::Code => Some("code"),
            Role::ColumnHeader => Some("columnheader"),
            Role::ComboBox | Role::EditableComboBox => Some("combobox"),
            Role::Comment => Some("comment"),
            Role::Complementary => Some("complementary"),
            Role::ContentInfo | Role::Footer => Some("contentinfo"),
            Role::Definition => Some("definition"),
            Role::ContentDeletion => Some("deletion"),
            Role::Dialog => Some("dialog"),
            Role::Document
            | Role::Iframe
            | Role::WebView
            | Role::RootWebArea
            | Role::Terminal
            | Role::PdfRoot => Some("document"),
            Role::Emphasis => Some("emphasis"),
            Role::Feed => Some("feed"),
            Role::Figure => Some("figure"),
            Role::Form => Some("form"),
            Role::GenericContainer => Some("generic"),
            Role::GraphicsDocument => Some("graphics-document"),
            Role::GraphicsObject => Some("graphics-object"),
            Role::GraphicsSymbol => Some("graphics-symbol"),
            Role::Grid | Role::ListGrid => Some("grid"),
            Role::GridCell => Some("gridcell"),
            Role::Group
            | Role::Details
            | Role::IframePresentational
            | Role::TitleBar
            | Role::LayoutTable
            | Role::LayoutTableCell
            | Role::LayoutTableRow
            | Role::Audio
            | Role::Video
            | Role::ListMarker
            | Role::EmbeddedObject
            | Role::ImeCandidate => Some("group"),
            Role::Heading => Some("heading"),
            Role::Image | Role::Canvas => Some("img"),
            Role::ContentInsertion => Some("insertion"),
            Role::Link => Some("link"),
            Role::List | Role::DescriptionList | Role::MenuListPopup => Some("list"),
            Role::ListBox => Some("listbox"),
            Role::ListItem => Some("listitem"),
            Role::Log => Some("log"),
            Role::Main => Some("main"),
            Role::Mark => Some("marker"),
            Role::Marquee => Some("marquee"),
            Role::Math => Some("math"),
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
            Role::Region
            | Role::Pane
            | Role::Window
            | Role::Keyboard
            | Role::Unknown
            | Role::ScrollView
            | Role::Caret => Some("region"),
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
            Role::Strong => Some("strong"),
            // subscript
            Role::Suggestion => Some("suggestion"),
            // superscript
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
            Role::Time => Some("time"),
            Role::Timer => Some("timer"),
            Role::Toolbar => Some("toolbar"),
            Role::Tooltip => Some("tooltip"),
            Role::Tree => Some("tree"),
            Role::TreeGrid => Some("treegrid"),
            Role::TreeItem => Some("treeitem"),
            _ => {
                // TODO: Expose more ARIA roles.
                None
            }
        }
        .map(|s| StrWrapper::new(s, self.string_buffer))
    }

    pub(crate) fn name(&mut self) -> Option<WideString<'_>> {
        let mut result = WideString::new(self.string_buffer);
        if self.node.label_comes_from_value() {
            self.node.write_value(&mut result)
        } else {
            self.node.write_label(&mut result)
        }
        .unwrap()
        .then_some(result)
    }

    fn description(&mut self) -> Option<WideString<'_>> {
        self.node.description().map(|s| {
            let mut result = WideString::new(self.string_buffer);
            result.write_str(&s).unwrap();
            result
        })
    }

    fn culture(&self) -> Option<LocaleName<'_>> {
        self.node.language().map(LocaleName)
    }

    fn placeholder(&mut self) -> Option<StrWrapper<'_>> {
        self.node
            .placeholder()
            .map(|s| StrWrapper::new(s, self.string_buffer))
    }

    fn is_content_element(&self) -> bool {
        filter(self.node) == FilterResult::Include
    }

    fn aria_properties(&mut self) -> Option<WideString<'_>> {
        let mut result = WideString::new(self.string_buffer);
        let mut properties = AriaProperties::new(&mut result);

        // TODO: Atomic, and busy flags should include false when explicitly set to that
        if self.node.is_live_atomic() {
            properties.write_bool_property("atomic", true).unwrap();
        }

        if let Some(label) = self.node.braille_label() {
            properties.write_property("braillelabel", label).unwrap();
        }

        if let Some(description) = self.node.braille_role_description() {
            properties
                .write_property("brailleroledescription", description)
                .unwrap();
        }

        if self.node.is_busy() {
            properties.write_bool_property("busy", true).unwrap();
        }

        if let Some(colindextext) = self.node.column_index_text() {
            properties
                .write_property("colindextext", colindextext)
                .unwrap();
        }

        if let Some(current) = self.node.aria_current() {
            if current != AriaCurrent::False {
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

        if let Some(level) = self.node.level() {
            properties.write_usize_property("level", level).unwrap();
        }

        if self.node.is_multiline() {
            properties.write_bool_property("multiline", true).unwrap();
        }

        if let Some(rowindextext) = self.node.row_index_text() {
            properties
                .write_property("rowindextext", rowindextext)
                .unwrap();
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

        if properties.has_properties() {
            Some(result)
        } else {
            None
        }
    }

    fn is_enabled(&self) -> bool {
        !self.node.is_disabled()
    }

    fn is_focusable(&self) -> bool {
        self.node.is_focusable(&filter)
    }

    fn is_focused(&self) -> bool {
        self.node.is_focused()
    }

    fn live_setting(&self) -> LiveSetting {
        let live = self.node.live();
        match live {
            Live::Off => Off,
            Live::Polite => Polite,
            Live::Assertive => Assertive,
        }
    }

    fn automation_id(&mut self) -> Option<StrWrapper<'_>> {
        self.node
            .html_id()
            .or_else(|| self.node.author_id())
            .map(|s| StrWrapper::new(s, self.string_buffer))
    }

    fn class_name(&mut self) -> Option<StrWrapper<'_>> {
        self.node
            .class_name()
            .map(|s| StrWrapper::new(s, self.string_buffer))
    }

    fn orientation(&self) -> OrientationType {
        match self.node.orientation() {
            Some(Orientation::Horizontal) => OrientationType_Horizontal,
            Some(Orientation::Vertical) => OrientationType_Vertical,
            None => OrientationType_None,
        }
    }

    fn is_toggle_pattern_supported(&self) -> bool {
        self.node.toggled().is_some() && !self.is_selection_item_pattern_supported()
    }

    fn toggle_state(&self) -> ToggleState {
        match self.node.toggled().unwrap() {
            Toggled::False => ToggleState_Off,
            Toggled::True => ToggleState_On,
            Toggled::Mixed => ToggleState_Indeterminate,
        }
    }

    fn is_invoke_pattern_supported(&self) -> bool {
        self.node.is_invocable(&filter)
    }

    fn is_value_pattern_supported(&self) -> bool {
        if self.node.supports_url() {
            return true;
        }
        self.node.has_value() && !self.node.label_comes_from_value()
    }

    fn is_range_value_pattern_supported(&self) -> bool {
        self.node.numeric_value().is_some()
    }

    fn value(&mut self) -> WideString<'_> {
        if let Some(url) = self.node.supports_url().then(|| self.node.url()).flatten() {
            let mut result = WideString::new(self.string_buffer);
            result.write_str(url).unwrap();
            return result;
        }
        let mut result = WideString::new(self.string_buffer);
        self.node.write_value(&mut result).unwrap();
        result
    }

    fn is_read_only(&self) -> bool {
        self.node.is_read_only()
    }

    fn numeric_value(&self) -> f64 {
        self.node.numeric_value().unwrap()
    }

    fn min_numeric_value(&self) -> f64 {
        self.node.min_numeric_value().unwrap_or(0.0)
    }

    fn max_numeric_value(&self) -> f64 {
        self.node.max_numeric_value().unwrap_or(0.0)
    }

    fn numeric_value_step(&self) -> f64 {
        self.node.numeric_value_step().unwrap_or(0.0)
    }

    fn numeric_value_jump(&self) -> f64 {
        self.node
            .numeric_value_jump()
            .unwrap_or_else(|| self.numeric_value_step())
    }

    fn is_required(&self) -> bool {
        self.node.is_required()
    }

    fn is_scroll_item_pattern_supported(&self) -> bool {
        self.node.supports_action(Action::ScrollIntoView, &filter)
    }

    pub(crate) fn is_selection_item_pattern_supported(&self) -> bool {
        match self.node.role() {
            // TODO: tables (#29)
            // https://www.w3.org/TR/core-aam-1.1/#mapping_state-property_table
            // SelectionItem.IsSelected is exposed when aria-checked is True or
            // False, for 'radio' and 'menuitemradio' roles.
            Role::RadioButton | Role::MenuItemRadio => {
                matches!(self.node.toggled(), Some(Toggled::True | Toggled::False))
            }
            // https://www.w3.org/TR/wai-aria-1.1/#aria-selected
            // SelectionItem.IsSelected is exposed when aria-select is True or False.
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
            // https://www.w3.org/TR/core-aam-1.1/#mapping_state-property_table
            // SelectionItem.IsSelected is set according to the True or False
            // value of aria-checked for 'radio' and 'menuitemradio' roles.
            Role::RadioButton | Role::MenuItemRadio => self.node.toggled() == Some(Toggled::True),
            // https://www.w3.org/TR/wai-aria-1.1/#aria-selected
            // SelectionItem.IsSelected is set according to the True or False
            // value of aria-selected.
            _ => self.node.is_selected().unwrap_or(false),
        }
    }

    fn position_in_set(&self) -> Option<i32> {
        self.node
            .position_in_set()
            .and_then(|p| p.try_into().ok())
            .map(|p: i32| p + 1)
    }

    fn size_of_set(&self) -> Option<i32> {
        // Rune (vendor/accesskit_windows.patch): a levelled item in a flat tree carries its own
        // level's set size; read it on item roles before falling back to the container, so
        // containers never report their children's count as their own sibling set size.
        (self.node.is_item_like() || self.node.role() == Role::Row)
            .then(|| self.node.size_of_set())
            .flatten()
            .or_else(|| self.node.size_of_set_from_container(&filter))
            .and_then(|s| s.try_into().ok())
    }

    fn level(&self) -> Option<i32> {
        self.node
            .level()
            .and_then(|level| level.checked_add(1))
            .and_then(|level| level.try_into().ok())
    }

    fn is_selection_pattern_supported(&self) -> bool {
        self.node.is_container_with_selectable_children()
    }

    fn is_multiselectable(&self) -> bool {
        self.node.is_multiselectable()
    }

    fn is_text_pattern_supported(&self) -> bool {
        self.node.supports_text_ranges() || long_text(&self.node).is_some()
    }

    fn is_expand_collapse_pattern_supported(&self) -> bool {
        self.node.supports_expand_collapse()
    }

    fn expand_collapse_state(&self) -> ExpandCollapseState {
        match self.node.data().is_expanded() {
            Some(true) => ExpandCollapseState_Expanded,
            Some(false) => ExpandCollapseState_Collapsed,
            // TODO: Handle the menu button case. (#27)
            None => ExpandCollapseState_LeafNode,
        }
    }

    fn is_password(&self) -> bool {
        self.node.is_password_input()
    }

    fn is_dialog(&self) -> bool {
        self.node.is_dialog()
    }

    // Rune (vendor/accesskit_windows.patch): headings and landmarks as UIA reports them, which
    // Narrator's and NVDA's heading and landmark navigation read, as Chromium maps ARIA's.
    fn heading_level(&self) -> Option<i32> {
        if self.node.role() != Role::Heading {
            return None;
        }
        // ARIA's default heading level is 2.
        let level = self.node.level().map_or(2, |l| l + 1).clamp(1, 9) as i32;
        Some(HeadingLevel1.0 + level - 1)
    }

    fn landmark_type(&self) -> Option<i32> {
        let id = match self.node.role() {
            Role::Main => UIA_MainLandmarkTypeId,
            Role::Navigation => UIA_NavigationLandmarkTypeId,
            Role::Search => UIA_SearchLandmarkTypeId,
            Role::Form if self.node.label().is_some() => UIA_FormLandmarkTypeId,
            Role::Banner | Role::Header | Role::Complementary | Role::ContentInfo | Role::Footer => UIA_CustomLandmarkTypeId,
            Role::Region if self.node.label().is_some() => UIA_CustomLandmarkTypeId,
            _ => return None,
        };
        Some(id.0)
    }

    fn localized_landmark_type(&mut self) -> Option<StrWrapper<'_>> {
        let name = match self.node.role() {
            Role::Banner | Role::Header => "banner",
            Role::Complementary => "complementary",
            Role::ContentInfo | Role::Footer => "content information",
            Role::Region if self.node.label().is_some() => "region",
            _ => return None,
        };
        Some(StrWrapper::new(name, self.string_buffer))
    }

    fn is_window_pattern_supported(&self) -> bool {
        self.node.is_dialog()
    }

    fn is_modal(&self) -> bool {
        self.node.is_modal()
    }

    pub(crate) fn enqueue_property_changes(
        &mut self,
        queue: &mut Vec<QueuedEvent>,
        context: &Arc<Context>,
        element: &IRawElementProviderSimple,
        old: &mut NodeWrapper,
    ) {
        self.enqueue_simple_property_changes(queue, context, element, old);
        self.enqueue_pattern_property_changes(queue, element, old);
        self.enqueue_property_implied_events(queue, element, old);
    }

    fn enqueue_property_implied_events(
        &self,
        queue: &mut Vec<QueuedEvent>,
        element: &IRawElementProviderSimple,
        old: &NodeWrapper,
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

fn long_value_unchanged(new: &NodeRef, old: &NodeRef) -> bool {
    long_text(new).is_some() && long_text(old).is_some() && new.raw_value() == old.raw_value()
}

fn enqueue_property_change(
    queue: &mut Vec<QueuedEvent>,
    element: &IRawElementProviderSimple,
    property_id: UIA_PROPERTY_ID,
    old_value: Variant,
    new_value: Variant,
) {
    let old_value: VARIANT = old_value.into();
    let new_value: VARIANT = new_value.into();
    queue.push(QueuedEvent::PropertyChanged {
        element: element.clone(),
        property_id,
        old_value,
        new_value,
    });
}

#[implement(
    IRawElementProviderSimple,
    IRawElementProviderFragment,
    IRawElementProviderFragmentRoot,
    IToggleProvider,
    IInvokeProvider,
    IValueProvider,
    IRangeValueProvider,
    IScrollProvider,
    IScrollItemProvider,
    ISelectionItemProvider,
    ISelectionProvider,
    ITextProvider,
    ITextProvider2,
    IExpandCollapseProvider,
    IWindowProvider,
    IGridItemProvider,
    IGridProvider,
    ITableItemProvider,
    ITableProvider
)]
pub(crate) struct PlatformNode {
    pub(crate) context: Weak<Context>,
    pub(crate) node_id: Option<FullNodeId>,
}

impl PlatformNode {
    pub(crate) fn new(context: &Arc<Context>, node_id: FullNodeId) -> ComObject<Self> {
        Self {
            context: Arc::downgrade(context),
            node_id: Some(node_id),
        }
        .into_object()
    }

    pub(crate) fn unspecified_root(context: &Arc<Context>) -> ComObject<Self> {
        Self {
            context: Arc::downgrade(context),
            node_id: None,
        }
        .into_object()
    }

    fn upgrade_context(&self) -> Result<Arc<Context>> {
        Context::upgrade(&self.context)
    }

    fn with_tree_state_and_context<F, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&TreeState, &Arc<Context>) -> Result<T>,
    {
        self.with_tree_and_context(|tree, context| f(tree.state(), context))
    }

    fn with_tree_and_context<F, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&Tree, &Arc<Context>) -> Result<T>,
    {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let context = self.upgrade_context()?;
            let tree = context.read_tree();
            f(&tree, &context)
        }))
        .unwrap_or_else(|_| Err(element_not_available()))
    }

    fn node<'a>(&self, tree: &'a Tree) -> Result<NodeRef<'a>> {
        let state = tree.state();
        if let Some(id) = self.node_id {
            if let Some(node) = state.node_by_id(id) {
                Ok(node)
            } else {
                Err(element_not_available())
            }
        } else {
            Ok(state.root())
        }
    }

    fn node_with_location<'a>(&self, tree: &'a Tree) -> Result<(NodeRef<'a>, NodeId, TreeId)> {
        let node = self.node(tree)?;
        let (local_id, tree_id) = tree
            .state()
            .locate_node(node.id())
            .ok_or_else(element_not_available)?;
        Ok((node, local_id, tree_id))
    }

    fn resolve_with_context<F, T>(&self, f: F) -> Result<T>
    where
        for<'a> F: FnOnce(NodeRef<'a>, &Arc<Context>) -> Result<T>,
    {
        self.with_tree_and_context(|tree, context| {
            let node = self.node(tree)?;
            f(node, context)
        })
    }

    fn resolve_with_tree_state_and_context<F, T>(&self, f: F) -> Result<T>
    where
        for<'a> F: FnOnce(NodeRef<'a>, &TreeState, &Arc<Context>) -> Result<T>,
    {
        self.with_tree_and_context(|tree, context| {
            let node = self.node(tree)?;
            f(node, tree.state(), context)
        })
    }

    fn resolve<F, T>(&self, f: F) -> Result<T>
    where
        for<'a> F: FnOnce(NodeRef<'a>) -> Result<T>,
    {
        self.resolve_with_context(|node, _| f(node))
    }

    fn resolve_with_context_for_text_pattern<F, T>(&self, f: F) -> Result<T>
    where
        for<'a> F: FnOnce(NodeRef<'a>, &Arc<Context>) -> Result<T>,
    {
        self.with_tree_and_context(|tree, context| {
            context.mark_tree_traversed();
            let node = self.node(tree)?;
            if node.supports_text_ranges() {
                f(node, context)
            } else {
                Err(element_not_available())
            }
        })
    }

    /// Rune: if this node is a long field ([`long_text`]), its range `f` picks, in its value's
    /// bytes.
    fn long_range(&self, f: impl FnOnce(Text, &TextSelection) -> (usize, usize)) -> Result<Option<ITextRangeProvider>> {
        self.resolve_with_context(|node, context| {
            context.mark_tree_traversed();
            Ok(long_text(&node).map(|(text, selection)| {
                let (a, b) = f(text, selection);
                let (a, b) = (text.clamp(a.min(b)), text.clamp(a.max(b)));
                PlatformTextRange::new_long(&self.context, node.id(), a, b).into()
            }))
        })
    }

    fn resolve_for_text_pattern<F, T>(&self, f: F) -> Result<T>
    where
        for<'a> F: FnOnce(NodeRef<'a>) -> Result<T>,
    {
        self.resolve_with_context_for_text_pattern(|node, _| f(node))
    }

    fn do_complex_action<F>(&self, f: F) -> Result<()>
    where
        for<'a> F: FnOnce(NodeRef<'a>, NodeId, TreeId) -> Result<Option<ActionRequest>>,
    {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let context = self.upgrade_context()?;
            if context.is_placeholder.load(Ordering::SeqCst) {
                return Err(element_not_enabled());
            }
            let tree = context.read_tree();
            let (node, target_node, target_tree) = self.node_with_location(&tree)?;
            if let Some(request) = f(node, target_node, target_tree)? {
                drop(tree);
                context.do_action(request);
            }
            Ok(())
        }))
        .unwrap_or_else(|_| Err(element_not_available()))
    }

    fn do_action<F>(&self, f: F) -> Result<()>
    where
        F: FnOnce() -> (Action, Option<ActionData>),
    {
        self.do_complex_action(|node, target_node, target_tree| {
            if node.is_disabled() {
                return Err(element_not_enabled());
            }
            let (action, data) = f();
            Ok(Some(ActionRequest {
                action,
                target_tree,
                target_node,
                data,
            }))
        })
    }

    fn click(&self) -> Result<()> {
        self.do_action(|| (Action::Click, None))
    }

    fn set_expanded(&self, expanded: bool) -> Result<()> {
        self.do_complex_action(|node, target_node, target_tree| {
            if node.is_disabled() {
                return Err(element_not_enabled());
            }
            let Some(current) = node.data().is_expanded() else {
                return Err(invalid_operation());
            };
            if current == expanded {
                return Err(invalid_operation());
            }
            Ok(Some(ActionRequest {
                action: if expanded {
                    Action::Expand
                } else {
                    Action::Collapse
                },
                target_tree,
                target_node,
                data: None,
            }))
        })
    }

    fn set_selected(&self, selected: bool) -> Result<()> {
        self.do_complex_action(|node, target_node, target_tree| {
            if node.is_disabled() {
                return Err(element_not_enabled());
            }
            let mut buffer = StringBuffer::acquire();
            let wrapper = NodeWrapper {
                node: &node,
                string_buffer: &mut buffer,
            };
            if selected == wrapper.is_selected() {
                return Ok(None);
            }
            Ok(Some(ActionRequest {
                action: Action::Click,
                target_tree,
                target_node,
                data: None,
            }))
        })
    }

    fn scroll(&self, horizontal_amount: ScrollAmount, vertical_amount: ScrollAmount) -> Result<()> {
        let horiz =
            scroll_amount_action(horizontal_amount, Action::ScrollLeft, Action::ScrollRight)?;
        let vert = scroll_amount_action(vertical_amount, Action::ScrollUp, Action::ScrollDown)?;
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let context = self.upgrade_context()?;
            context.mark_tree_traversed();
            if context.is_placeholder.load(Ordering::SeqCst) {
                return Err(element_not_enabled());
            }
            let requests = {
                let tree = context.read_tree();
                let (node, target_node, target_tree) = self.node_with_location(&tree)?;
                if node.is_disabled() {
                    return Err(element_not_enabled());
                }
                let mut buffer = StringBuffer::acquire();
                let wrapper = NodeWrapper {
                    node: &node,
                    string_buffer: &mut buffer,
                };
                let mut requests = Vec::new();
                if let Some((action, unit)) = horiz {
                    if !wrapper.is_horizontally_scrollable()
                        || !node.supports_action(action, &filter)
                    {
                        return Err(invalid_operation());
                    }
                    requests.push(ActionRequest {
                        action,
                        target_tree,
                        target_node,
                        data: Some(ActionData::ScrollUnit(unit)),
                    });
                }
                if let Some((action, unit)) = vert {
                    if !wrapper.is_vertically_scrollable()
                        || !node.supports_action(action, &filter)
                    {
                        return Err(invalid_operation());
                    }
                    requests.push(ActionRequest {
                        action,
                        target_tree,
                        target_node,
                        data: Some(ActionData::ScrollUnit(unit)),
                    });
                }
                requests
            };
            context.do_actions(requests);
            Ok(())
        }))
        .unwrap_or_else(|_| Err(element_not_available()))
    }

    fn set_scroll_percent(&self, horizontal_percent: f64, vertical_percent: f64) -> Result<()> {
        let horiz = validate_scroll_percent(horizontal_percent)?;
        let vert = validate_scroll_percent(vertical_percent)?;
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let context = self.upgrade_context()?;
            context.mark_tree_traversed();
            if context.is_placeholder.load(Ordering::SeqCst) {
                return Err(element_not_enabled());
            }
            enum Dispatch {
                None,
                Action(ActionRequest),
                Partial(PartialScrollOffset),
            }
            let dispatch = {
                let tree = context.read_tree();
                let (node, target_node, target_tree) = self.node_with_location(&tree)?;
                if node.is_disabled() {
                    return Err(element_not_enabled());
                }
                if horiz.is_none() && vert.is_none() {
                    Dispatch::None
                } else if !node.supports_action(Action::SetScrollOffset, &filter) {
                    return Err(invalid_operation());
                } else {
                    let mut buffer = StringBuffer::acquire();
                    let wrapper = NodeWrapper {
                        node: &node,
                        string_buffer: &mut buffer,
                    };
                    let x = match horiz {
                        Some(pct) => {
                            let Some((_, min, max)) = wrapper.scroll_range_x() else {
                                return Err(invalid_operation());
                            };
                            Some(offset_for_percent(pct, min, max))
                        }
                        None => None,
                    };
                    let y = match vert {
                        Some(pct) => {
                            let Some((_, min, max)) = wrapper.scroll_range_y() else {
                                return Err(invalid_operation());
                            };
                            Some(offset_for_percent(pct, min, max))
                        }
                        None => None,
                    };
                    if let (Some(x), Some(y)) = (x, y) {
                        let _ = context.resolve_pending_scroll_offset(
                            node.id(),
                            Some(x),
                            Some(y),
                            x,
                            y,
                        );
                        Dispatch::Action(ActionRequest {
                            action: Action::SetScrollOffset,
                            target_tree,
                            target_node,
                            data: Some(ActionData::SetScrollOffset(Point::new(x, y))),
                        })
                    } else if context.scroll_offset_handler.is_some() {
                        Dispatch::Partial(PartialScrollOffset {
                            target_tree,
                            target_node,
                            x,
                            y,
                        })
                    } else {
                        let snap_x = node.scroll_x().filter(|v| v.is_finite()).unwrap_or(0.0);
                        let snap_y = node.scroll_y().filter(|v| v.is_finite()).unwrap_or(0.0);
                        let point = context.resolve_pending_scroll_offset(
                            node.id(),
                            x,
                            y,
                            snap_x,
                            snap_y,
                        );
                        Dispatch::Action(ActionRequest {
                            action: Action::SetScrollOffset,
                            target_tree,
                            target_node,
                            data: Some(ActionData::SetScrollOffset(point)),
                        })
                    }
                }
            };
            match dispatch {
                Dispatch::None => {}
                Dispatch::Action(request) => context.do_action(request),
                Dispatch::Partial(offset) => {
                    if let Some(handler) = &context.scroll_offset_handler {
                        handler.call(offset);
                    }
                }
            }
            Ok(())
        }))
        .unwrap_or_else(|_| Err(element_not_available()))
    }

    fn is_root(&self, state: &TreeState) -> bool {
        self.node_id.is_some_and(|id| id == state.root_id())
    }
}

#[allow(non_snake_case)]
impl IRawElementProviderSimple_Impl for PlatformNode_Impl {
    fn ProviderOptions(&self) -> Result<ProviderOptions> {
        Ok(ProviderOptions_ServerSideProvider)
    }

    fn GetPatternProvider(&self, pattern_id: UIA_PATTERN_ID) -> Result<IUnknown> {
        self.pattern_provider(pattern_id)
    }

    fn GetPropertyValue(&self, property_id: UIA_PROPERTY_ID) -> Result<VARIANT> {
        self.resolve_with_tree_state_and_context(|node, state, context| {
            if !node.is_root() {
                context.mark_tree_traversed();
            }
            let mut buffer = StringBuffer::acquire();
            let mut wrapper = NodeWrapper {
                node: &node,
                string_buffer: &mut buffer,
            };
            let mut result = wrapper.get_property_value(property_id);
            if result.is_empty() {
                if node.is_root() {
                    match property_id {
                        UIA_NamePropertyId => {
                            result = window_title(context.hwnd, &mut buffer).into();
                        }
                        UIA_NativeWindowHandlePropertyId => {
                            result = (context.hwnd.0.0 as i32).into();
                        }
                        _ => (),
                    }
                }
                match property_id {
                    UIA_FrameworkIdPropertyId => {
                        result = StrWrapper::new(state.toolkit_name(), &mut buffer).into()
                    }
                    UIA_ProviderDescriptionPropertyId => {
                        result = toolkit_description(state, &mut buffer).into()
                    }
                    UIA_ControllerForPropertyId => {
                        let controlled: Vec<IUnknown> = node
                            .controls()
                            .filter(|controlled| filter(controlled) == FilterResult::Include)
                            .map(|controlled| context.get_or_create_platform_node(controlled.id()))
                            .map(|result| result.into_interface::<IRawElementProviderSimple>())
                            .filter_map(|controlled| controlled.cast::<IUnknown>().ok())
                            .collect();
                        result = controlled.into();
                    }
                    _ => (),
                }
            }
            Ok(result.into())
        })
    }

    fn HostRawElementProvider(&self) -> Result<IRawElementProviderSimple> {
        self.with_tree_state_and_context(|state, context| {
            if self.is_root(state) {
                unsafe { UiaHostProviderFromHwnd(context.hwnd.0) }
            } else {
                Err(Error::empty())
            }
        })
    }
}

#[allow(non_snake_case)]
impl IRawElementProviderFragment_Impl for PlatformNode_Impl {
    fn Navigate(&self, direction: NavigateDirection) -> Result<IRawElementProviderFragment> {
        self.resolve_with_context(|node, context| {
            if matches!(
                direction,
                NavigateDirection_FirstChild
                    | NavigateDirection_LastChild
                    | NavigateDirection_NextSibling
                    | NavigateDirection_PreviousSibling
            ) {
                context.mark_tree_traversed();
            }
            let result = match direction {
                NavigateDirection_Parent => node.filtered_parent(&filter_with_root_exception),
                NavigateDirection_NextSibling => node.following_filtered_siblings(&filter).next(),
                NavigateDirection_PreviousSibling => {
                    node.preceding_filtered_siblings(&filter).next()
                }
                NavigateDirection_FirstChild => node.filtered_children(&filter).next(),
                NavigateDirection_LastChild => node.filtered_children(&filter).next_back(),
                _ => None,
            };
            match result {
                Some(result) => Ok(context
                    .get_or_create_platform_node(result.id())
                    .into_interface()),
                None => Err(Error::empty()),
            }
        })
    }

    fn GetRuntimeId(&self) -> Result<*mut SAFEARRAY> {
        let node_id = if let Some(id) = self.node_id {
            id
        } else {
            // Since this `PlatformNode` isn't associated with a specific
            // node ID, but always uses whatever node is currently the root,
            // we shouldn't return a UIA runtime ID calculated from an
            // AccessKit node ID, as we normally do. Fortunately,
            // UIA doesn't seem to actually call `GetRuntimeId` on the root.
            return Err(not_implemented());
        };
        let runtime_id = runtime_id_from_node_id(node_id);
        Ok(safe_array_from_i32_slice(&runtime_id))
    }

    fn BoundingRectangle(&self) -> Result<UiaRect> {
        self.resolve_with_context(|node, context| {
            if !node.is_root() {
                context.mark_tree_traversed();
            }
            let rect = node.bounding_box().map_or(UiaRect::default(), |rect| {
                let client_top_left = context.client_top_left();
                UiaRect {
                    left: rect.x0 + client_top_left.x,
                    top: rect.y0 + client_top_left.y,
                    width: rect.width(),
                    height: rect.height(),
                }
            });
            Ok(rect)
        })
    }

    fn GetEmbeddedFragmentRoots(&self) -> Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }

    fn SetFocus(&self) -> Result<()> {
        self.do_action(|| (Action::Focus, None))
    }

    fn FragmentRoot(&self) -> Result<IRawElementProviderFragmentRoot> {
        self.with_tree_state_and_context(|state, context| {
            if self.is_root(state) {
                Ok(self.to_interface())
            } else {
                let root_id = state.root_id();
                Ok(context
                    .get_or_create_platform_node(root_id)
                    .into_interface())
            }
        })
    }
}

#[allow(non_snake_case)]
impl IRawElementProviderFragmentRoot_Impl for PlatformNode_Impl {
    fn ElementProviderFromPoint(&self, x: f64, y: f64) -> Result<IRawElementProviderFragment> {
        self.resolve_with_context(|node, context| {
            context.mark_tree_traversed();
            let client_top_left = context.client_top_left();
            let point = Point::new(x - client_top_left.x, y - client_top_left.y);
            let point = node.transform().inverse() * point;
            node.node_at_point(point, &filter).map_or_else(
                || Err(Error::empty()),
                |node| {
                    Ok(context
                        .get_or_create_platform_node(node.id())
                        .into_interface())
                },
            )
        })
    }

    fn GetFocus(&self) -> Result<IRawElementProviderFragment> {
        self.with_tree_state_and_context(|state, context| {
            if let Some(node) = state.focus() {
                let id = node.id();
                let self_id = if let Some(id) = self.node_id {
                    id
                } else {
                    state.root_id()
                };
                if id != self_id {
                    return Ok(context.get_or_create_platform_node(id).into_interface());
                }
            }
            Err(Error::empty())
        })
    }
}

macro_rules! properties {
    ($(($id:ident, $m:ident)),+) => {
        impl NodeWrapper<'_> {
            fn get_property_value(&mut self, property_id: UIA_PROPERTY_ID) -> Variant {
                match property_id {
                    $($id => {
                        self.$m().into()
                    })*
                    _ => Variant::empty()
                }
            }
            fn enqueue_simple_property_changes(
                &mut self,
                queue: &mut Vec<QueuedEvent>,
                context: &Arc<Context>,
                element: &IRawElementProviderSimple,
                old: &mut NodeWrapper,
            ) {
                $({
                    let old_value = old.$m();
                    let new_value = self.$m();
                    if old_value != new_value {
                        enqueue_property_change(
                            queue,
                            element,
                            $id,
                            old_value.into(),
                            new_value.into(),
                        );
                    }
                })*

                let mut old_controls = old.node.controls().filter(|controlled| filter(controlled) == FilterResult::Include);
                let mut new_controls = self.node.controls().filter(|controlled| filter(controlled) == FilterResult::Include);
                let mut are_equal = true;
                let mut controls: Vec<IUnknown> = Vec::new();
                loop {
                    let old_controlled = old_controls.next();
                    let new_controlled = new_controls.next();
                    match (old_controlled, new_controlled) {
                        (Some(a), Some(b)) => {
                            are_equal = are_equal && a.id() == b.id();
                            controls.push(context.get_or_create_platform_node(b.id()).into_interface::<IRawElementProviderSimple>().into());
                        }
                        (None, None) => break,
                        _ => are_equal = false,
                    }
                }
                if !are_equal {
                    enqueue_property_change(
                        queue,
                        &element,
                        UIA_ControllerForPropertyId,
                        Variant::empty(),
                        controls.into(),
                    );
                }
            }
        }
    };
}

macro_rules! patterns {
    ($(($pattern_id:ident, $provider_interface:ident, $provider_interface_impl:ident, $is_supported:ident, (
        $(($property_id:ident, $com_getter:ident, $getter:ident, $com_type:ident)),*
    ), (
        $($extra_trait_method:item),*
    ))),+) => {
        impl PlatformNode_Impl {
            fn pattern_provider(&self, pattern_id: UIA_PATTERN_ID) -> Result<IUnknown> {
                self.resolve_with_context(|node, context| {
                    if !node.is_root() {
                        context.mark_tree_traversed();
                    }
                    let mut buffer = StringBuffer::acquire();
                    let wrapper = NodeWrapper { node: &node, string_buffer: &mut buffer };
                    match pattern_id {
                        $($pattern_id if wrapper.$is_supported() => {
                            let intermediate: $provider_interface = self.to_interface();
                            return intermediate.cast();
                        })*
                        _ => (),
                    }
                    Err(Error::empty())
                })
            }
        }
        impl NodeWrapper<'_> {
            fn enqueue_pattern_property_changes(
                &mut self,
                queue: &mut Vec<QueuedEvent>,
                element: &IRawElementProviderSimple,
                old: &mut NodeWrapper,
            ) {
                $(if self.$is_supported() && old.$is_supported() {
                    $(
                    // Rune: a long field's unchanged value isn't copied twice to UTF-16 to find
                    // it unchanged (14.5 MB each way at 200,000 lines, on every caret move).
                    if !(stringify!($getter) == "value" && long_value_unchanged(&self.node, &old.node)) {
                        let old_value = old.$getter();
                        let new_value = self.$getter();
                        if old_value != new_value {
                            enqueue_property_change(
                                queue,
                                element,
                                $property_id,
                                old_value.into(),
                                new_value.into(),
                            );
                        }
                    })*
                })*
            }
        }
        $(#[allow(non_snake_case)]
        impl $provider_interface_impl for PlatformNode_Impl {
            $(fn $com_getter(&self) -> Result<$com_type> {
                self.resolve_with_context(|node, context| {
                    if !node.is_root() || matches!($pattern_id, UIA_ScrollPatternId) {
                        context.mark_tree_traversed();
                    }
                    let mut buffer = StringBuffer::acquire();
                    #[allow(unused_mut)]
                    let mut wrapper = NodeWrapper { node: &node, string_buffer: &mut buffer };
                    Ok(wrapper.$getter().into())
                })
            })*
            $($extra_trait_method)*
        })*
    };
}

properties! {
    (UIA_ControlTypePropertyId, control_type),
    (UIA_LocalizedControlTypePropertyId, localized_control_type),
    (UIA_AriaRolePropertyId, aria_role),
    (UIA_NamePropertyId, name),
    (UIA_FullDescriptionPropertyId, description),
    (UIA_CulturePropertyId, culture),
    (UIA_HelpTextPropertyId, placeholder),
    (UIA_IsContentElementPropertyId, is_content_element),
    (UIA_IsControlElementPropertyId, is_content_element),
    (UIA_IsEnabledPropertyId, is_enabled),
    (UIA_IsKeyboardFocusablePropertyId, is_focusable),
    (UIA_HasKeyboardFocusPropertyId, is_focused),
    (UIA_LiveSettingPropertyId, live_setting),
    (UIA_AutomationIdPropertyId, automation_id),
    (UIA_ClassNamePropertyId, class_name),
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

// Rune (vendor/accesskit_windows.patch): a table cell's place and span (UIA GridItem: Row, Column,
// RowSpan, ColumnSpan, ContainingGrid), its table's size (UIA Grid: RowCount, ColumnCount,
// GetItem), and column/row header associations (UIA Table: GetRowHeaders, GetColumnHeaders,
// RowOrColumnMajor; UIA TableItem: GetRowHeaderItems, GetColumnHeaderItems), from ARIA's row and
// column index, span, count and header roles.
fn is_table_role(role: Role) -> bool {
    matches!(role, Role::Table | Role::Grid | Role::TreeGrid)
}

fn is_cell_role(role: Role) -> bool {
    matches!(role, Role::Cell | Role::GridCell | Role::ColumnHeader | Role::RowHeader)
}

fn is_table_cell(node: &NodeRef) -> bool {
    is_cell_role(node.role()) && cell_row(node).is_some() && node.data().column_index().is_some()
}

/// A cell's row index, else its row's: ARIA's `aria-rowindex` on a row applies to its cells.
fn cell_row(node: &NodeRef) -> Option<usize> {
    node.data().row_index().or_else(|| node.filtered_parent(&filter).filter(|p| p.role() == Role::Row).and_then(|p| p.data().row_index()))
}

fn is_table(node: &NodeRef) -> bool {
    is_table_role(node.role()) && node.data().row_count().is_some() && node.data().column_count().is_some()
}

/// The table a cell belongs to: its nearest table, grid or tree grid, when that one has its row
/// and column counts (UIA Grid). A cell of a table without counts has no GridItem.
fn containing_grid<'a>(node: &NodeRef<'a>) -> Option<NodeRef<'a>> {
    let mut up = node.filtered_parent(&filter);
    while let Some(p) = up {
        if is_table_role(p.role()) {
            return is_table(&p).then_some(p);
        }
        up = p.filtered_parent(&filter);
    }
    None
}

/// The cell of `node`'s table covering `row`, `column` (0-based), not looking into a table inside it.
fn grid_item<'a>(node: &NodeRef<'a>, row: usize, column: usize) -> Option<NodeRef<'a>> {
    for child in node.filtered_children(&filter) {
        if is_table_cell(&child) {
            let d = child.data();
            let (r, c) = (cell_row(&child).unwrap_or(0), d.column_index().unwrap_or(0));
            let (h, w) = (d.row_span().unwrap_or(1).max(1), d.column_span().unwrap_or(1).max(1));
            if (r..r.saturating_add(h)).contains(&row) && (c..c.saturating_add(w)).contains(&column) {
                return Some(child);
            }
        } else if !is_table(&child) && let Some(found) = grid_item(&child, row, column) {
            return Some(found);
        }
    }
    None
}

fn ranges_overlap(a_start: usize, a_span: usize, b_start: usize, b_span: usize) -> bool {
    let a0 = a_start as u128;
    let a1 = a0 + a_span.max(1) as u128;
    let b0 = b_start as u128;
    let b1 = b0 + b_span.max(1) as u128;
    a0 < b1 && b0 < a1
}

/// Collects all headers of `header_role` belonging to `node`'s table in tree order, without
/// descending into nested tables or inside cells.
fn collect_table_headers<'a>(node: &NodeRef<'a>, header_role: Role, out: &mut Vec<NodeRef<'a>>) {
    for child in node.filtered_children(&filter) {
        let role = child.role();
        if role == header_role {
            out.push(child);
        } else if !is_cell_role(role) && !is_table_role(role) {
            collect_table_headers(&child, header_role, out);
        }
    }
}

fn table_headers<'a>(node: &NodeRef<'a>, header_role: Role) -> Vec<NodeRef<'a>> {
    if !is_table(node) {
        return Vec::new();
    }
    let mut headers = Vec::new();
    collect_table_headers(node, header_role, &mut headers);
    headers
}

fn cell_column_headers<'a>(cell: &NodeRef<'a>) -> Vec<NodeRef<'a>> {
    if !is_table_cell(cell) {
        return Vec::new();
    }
    let Some(grid) = containing_grid(cell) else {
        return Vec::new();
    };
    let cell_data = cell.data();
    let Some(cell_col) = cell_data.column_index() else {
        return Vec::new();
    };
    let cell_col_span = cell_data.column_span().unwrap_or(1).max(1);
    let cell_r = cell_row(cell);
    let cell_id = cell.id();
    let is_col_header = cell.role() == Role::ColumnHeader;

    let mut headers = Vec::new();
    collect_table_headers(&grid, Role::ColumnHeader, &mut headers);
    headers.retain(|header| {
        if header.id() == cell_id {
            return false;
        }
        if is_col_header && cell_row(header).zip(cell_r).is_some_and(|(hr, cr)| hr >= cr) {
            return false;
        }
        let Some(hdr_col) = header.data().column_index() else {
            return false;
        };
        let hdr_col_span = header.data().column_span().unwrap_or(1).max(1);
        ranges_overlap(cell_col, cell_col_span, hdr_col, hdr_col_span)
    });
    headers
}

fn cell_row_headers<'a>(cell: &NodeRef<'a>) -> Vec<NodeRef<'a>> {
    if !is_table_cell(cell) {
        return Vec::new();
    }
    let Some(grid) = containing_grid(cell) else {
        return Vec::new();
    };
    let Some(cell_r) = cell_row(cell) else {
        return Vec::new();
    };
    let cell_row_span = cell.data().row_span().unwrap_or(1).max(1);
    let cell_col = cell.data().column_index();
    let cell_id = cell.id();
    let is_row_header = cell.role() == Role::RowHeader;

    let mut headers = Vec::new();
    collect_table_headers(&grid, Role::RowHeader, &mut headers);
    headers.retain(|header| {
        if header.id() == cell_id {
            return false;
        }
        if is_row_header && header.data().column_index().zip(cell_col).is_some_and(|(hc, cc)| hc >= cc) {
            return false;
        }
        let Some(hdr_row) = cell_row(header) else {
            return false;
        };
        let hdr_row_span = header.data().row_span().unwrap_or(1).max(1);
        ranges_overlap(cell_r, cell_row_span, hdr_row, hdr_row_span)
    });
    headers
}

fn providers_safe_array(
    context: &Arc<Context>,
    ids: impl IntoIterator<Item = FullNodeId>,
) -> *mut SAFEARRAY {
    let items: Vec<IUnknown> = ids
        .into_iter()
        .map(|id| {
            context
                .get_or_create_platform_node(id)
                .into_interface::<IRawElementProviderSimple>()
        })
        .filter_map(|item| item.cast::<IUnknown>().ok())
        .collect();
    safe_array_from_com_slice(&items)
}

impl From<RowOrColumnMajor> for Variant {
    fn from(value: RowOrColumnMajor) -> Self {
        Self::from(value.0)
    }
}

fn as_i32(n: usize) -> i32 {
    i32::try_from(n).unwrap_or(i32::MAX)
}

impl NodeWrapper<'_> {
    fn is_grid_item_pattern_supported(&self) -> bool {
        is_table_cell(self.node) && containing_grid(self.node).is_some()
    }

    fn grid_row(&self) -> i32 {
        as_i32(cell_row(self.node).unwrap_or(0))
    }

    fn grid_column(&self) -> i32 {
        as_i32(self.node.data().column_index().unwrap_or(0))
    }

    fn grid_row_span(&self) -> i32 {
        as_i32(self.node.data().row_span().unwrap_or(1).max(1))
    }

    fn grid_column_span(&self) -> i32 {
        as_i32(self.node.data().column_span().unwrap_or(1).max(1))
    }

    fn is_grid_pattern_supported(&self) -> bool {
        is_table(self.node)
    }

    fn grid_row_count(&self) -> i32 {
        as_i32(self.node.data().row_count().unwrap_or(0))
    }

    fn grid_column_count(&self) -> i32 {
        as_i32(self.node.data().column_count().unwrap_or(0))
    }

    fn is_table_item_pattern_supported(&self) -> bool {
        self.is_grid_item_pattern_supported()
    }

    fn is_table_pattern_supported(&self) -> bool {
        self.is_grid_pattern_supported()
    }

    fn table_row_or_column_major(&self) -> RowOrColumnMajor {
        RowOrColumnMajor_RowMajor
    }

    // Rune (vendor/accesskit_windows.patch): UIA ScrollPattern properties derived from
    // AccessKit's scroll_x / scroll_y offsets, bounds, and local viewport dimensions.
    // Expose an axis (and UIA_ScrollPatternId itself) only when the node actually supports
    // scroll actions on that axis and has positive finite scroll travel (max > min), excluding
    // zero-range ScrollViews and read-only scroll-offset proxies.
    fn supports_horizontal_scroll_action(&self) -> bool {
        self.node.supports_action(Action::ScrollLeft, &filter)
            || self.node.supports_action(Action::ScrollRight, &filter)
            || self.node.supports_action(Action::SetScrollOffset, &filter)
    }

    fn supports_vertical_scroll_action(&self) -> bool {
        self.node.supports_action(Action::ScrollUp, &filter)
            || self.node.supports_action(Action::ScrollDown, &filter)
            || self.node.supports_action(Action::SetScrollOffset, &filter)
    }

    fn scroll_range_x(&self) -> Option<(f64, f64, f64)> {
        if !self.supports_horizontal_scroll_action() {
            return None;
        }
        axis_scroll_range(
            self.node.scroll_x(),
            self.node.scroll_x_min(),
            self.node.scroll_x_max(),
        )
    }

    fn scroll_range_y(&self) -> Option<(f64, f64, f64)> {
        if !self.supports_vertical_scroll_action() {
            return None;
        }
        axis_scroll_range(
            self.node.scroll_y(),
            self.node.scroll_y_min(),
            self.node.scroll_y_max(),
        )
    }

    fn is_horizontally_scrollable(&self) -> bool {
        self.scroll_range_x().is_some()
    }

    fn is_vertically_scrollable(&self) -> bool {
        self.scroll_range_y().is_some()
    }

    fn is_scroll_pattern_supported(&self) -> bool {
        self.is_horizontally_scrollable() || self.is_vertically_scrollable()
    }

    fn horizontal_scroll_percent(&self) -> f64 {
        match self.scroll_range_x() {
            Some((pos, min, max)) => scroll_percent(pos, min, max),
            None => UIA_ScrollPatternNoScroll,
        }
    }

    fn vertical_scroll_percent(&self) -> f64 {
        match self.scroll_range_y() {
            Some((pos, min, max)) => scroll_percent(pos, min, max),
            None => UIA_ScrollPatternNoScroll,
        }
    }

    fn horizontal_view_size(&self) -> f64 {
        match self.scroll_range_x() {
            Some((_, min, max)) => {
                scroll_view_size(self.node.raw_bounds().map(|r| r.width()), min, max)
            }
            None => 100.0,
        }
    }

    fn vertical_view_size(&self) -> f64 {
        match self.scroll_range_y() {
            Some((_, min, max)) => {
                scroll_view_size(self.node.raw_bounds().map(|r| r.height()), min, max)
            }
            None => 100.0,
        }
    }
}

fn axis_scroll_range(
    pos: Option<f64>,
    min: Option<f64>,
    max: Option<f64>,
) -> Option<(f64, f64, f64)> {
    let min = min?;
    let max = max?;
    if !min.is_finite() || !max.is_finite() || max <= min {
        return None;
    }
    let pos = pos.filter(|v| v.is_finite()).unwrap_or(min).clamp(min, max);
    Some((pos, min, max))
}

fn scroll_percent(pos: f64, min: f64, max: f64) -> f64 {
    if pos <= min {
        return 0.0;
    }
    if pos >= max {
        return 100.0;
    }
    let span = max - min;
    let frac = if span.is_finite() {
        (pos - min) / span
    } else {
        (pos * 0.5 - min * 0.5) / (max * 0.5 - min * 0.5)
    };
    let pct = (frac * 100.0).clamp(0.0, 100.0);
    if pct == 0.0 { 0.0 } else { pct }
}

fn scroll_view_size(viewport: Option<f64>, min: f64, max: f64) -> f64 {
    let Some(view) = viewport.filter(|v| v.is_finite() && *v > 0.0) else {
        return 0.0;
    };
    if !min.is_finite() || !max.is_finite() || max <= min {
        return 100.0;
    }
    let span = max - min;
    let (scaled_view, scaled_span) = if span.is_finite() {
        let scale = view.max(span);
        (view / scale, span / scale)
    } else {
        // `max - min` overflowed `f64::MAX` (e.g. `min = -1e308, max = 1e308`): halve both
        // viewport and bounds so neither subtraction nor addition overflows.
        let half_span = max * 0.5 - min * 0.5;
        let half_view = view * 0.5;
        let scale = half_view.max(half_span);
        (half_view / scale, half_span / scale)
    };
    let denom = scaled_view + scaled_span;
    if !denom.is_finite() || denom <= 0.0 {
        return 0.0;
    }
    let pct = (scaled_view / denom * 100.0).clamp(0.0, 100.0);
    if pct == 0.0 { 0.0 } else { pct }
}

fn offset_for_percent(percent: f64, min: f64, max: f64) -> f64 {
    if percent <= 0.0 {
        return min;
    }
    if percent >= 100.0 {
        return max;
    }
    let t = percent / 100.0;
    let span = max - min;
    let raw = if span.is_finite() {
        min + span * t
    } else {
        min * (1.0 - t) + max * t
    };
    let clamped = raw.clamp(min, max);
    if clamped == 0.0 { 0.0 } else { clamped }
}

fn scroll_amount_action(
    amount: ScrollAmount,
    dec: Action,
    inc: Action,
) -> Result<Option<(Action, ScrollUnit)>> {
    match amount {
        ScrollAmount_NoAmount => Ok(None),
        ScrollAmount_SmallDecrement => Ok(Some((dec, ScrollUnit::Item))),
        ScrollAmount_LargeDecrement => Ok(Some((dec, ScrollUnit::Page))),
        ScrollAmount_SmallIncrement => Ok(Some((inc, ScrollUnit::Item))),
        ScrollAmount_LargeIncrement => Ok(Some((inc, ScrollUnit::Page))),
        _ => Err(invalid_arg()),
    }
}

fn validate_scroll_percent(percent: f64) -> Result<Option<f64>> {
    if percent == UIA_ScrollPatternNoScroll {
        return Ok(None);
    }
    if !percent.is_finite() || !(0.0..=100.0).contains(&percent) {
        return Err(invalid_arg());
    }
    Ok(Some(percent))
}

patterns! {
    (UIA_TableItemPatternId, ITableItemProvider, ITableItemProvider_Impl, is_table_item_pattern_supported, (), (
        fn GetRowHeaderItems(&self) -> Result<*mut SAFEARRAY> {
            self.resolve_with_context(|node, context| {
                let headers = cell_row_headers(&node);
                Ok(providers_safe_array(context, headers.into_iter().map(|n| n.id())))
            })
        },

        fn GetColumnHeaderItems(&self) -> Result<*mut SAFEARRAY> {
            self.resolve_with_context(|node, context| {
                let headers = cell_column_headers(&node);
                Ok(providers_safe_array(context, headers.into_iter().map(|n| n.id())))
            })
        }
    )),
    (UIA_TablePatternId, ITableProvider, ITableProvider_Impl, is_table_pattern_supported, (
        (UIA_TableRowOrColumnMajorPropertyId, RowOrColumnMajor, table_row_or_column_major, RowOrColumnMajor)
    ), (
        fn GetRowHeaders(&self) -> Result<*mut SAFEARRAY> {
            self.resolve_with_context(|node, context| {
                let headers = table_headers(&node, Role::RowHeader);
                Ok(providers_safe_array(context, headers.into_iter().map(|n| n.id())))
            })
        },

        fn GetColumnHeaders(&self) -> Result<*mut SAFEARRAY> {
            self.resolve_with_context(|node, context| {
                let headers = table_headers(&node, Role::ColumnHeader);
                Ok(providers_safe_array(context, headers.into_iter().map(|n| n.id())))
            })
        }
    )),
    (UIA_GridItemPatternId, IGridItemProvider, IGridItemProvider_Impl, is_grid_item_pattern_supported, (
        (UIA_GridItemRowPropertyId, Row, grid_row, i32),
        (UIA_GridItemColumnPropertyId, Column, grid_column, i32),
        (UIA_GridItemRowSpanPropertyId, RowSpan, grid_row_span, i32),
        (UIA_GridItemColumnSpanPropertyId, ColumnSpan, grid_column_span, i32)
    ), (
        fn ContainingGrid(&self) -> Result<IRawElementProviderSimple> {
            self.resolve_with_context(|node, context| match containing_grid(&node) {
                Some(grid) => Ok(context.get_or_create_platform_node(grid.id()).into_interface()),
                None => Err(E_FAIL.into()),
            })
        }
    )),
    (UIA_GridPatternId, IGridProvider, IGridProvider_Impl, is_grid_pattern_supported, (
        (UIA_GridRowCountPropertyId, RowCount, grid_row_count, i32),
        (UIA_GridColumnCountPropertyId, ColumnCount, grid_column_count, i32)
    ), (
        fn GetItem(&self, row: i32, column: i32) -> Result<IRawElementProviderSimple> {
            self.resolve_with_context(|node, context| {
                let (Ok(row), Ok(column)) = (usize::try_from(row), usize::try_from(column)) else { return Err(E_INVALIDARG.into()) };
                match grid_item(&node, row, column) {
                    Some(cell) => Ok(context.get_or_create_platform_node(cell.id()).into_interface()),
                    None => Err(E_INVALIDARG.into()),
                }
            })
        }
    )),
    (UIA_TogglePatternId, IToggleProvider, IToggleProvider_Impl, is_toggle_pattern_supported, (
        (UIA_ToggleToggleStatePropertyId, ToggleState, toggle_state, ToggleState)
    ), (
        fn Toggle(&self) -> Result<()> {
            self.click()
        }
    )),
    (UIA_InvokePatternId, IInvokeProvider, IInvokeProvider_Impl, is_invoke_pattern_supported, (), (
        fn Invoke(&self) -> Result<()> {
            self.click()
        }
    )),
    (UIA_ValuePatternId, IValueProvider, IValueProvider_Impl, is_value_pattern_supported, (
        (UIA_ValueValuePropertyId, Value, value, BSTR),
        (UIA_ValueIsReadOnlyPropertyId, IsReadOnly, is_read_only, BOOL)
    ), (
        fn SetValue(&self, value: &PCWSTR) -> Result<()> {
            self.do_action(|| {
                let value = unsafe { value.to_string() }.unwrap();
                (Action::SetValue, Some(ActionData::Value(value.into())))
            })
        }
    )),
    (UIA_RangeValuePatternId, IRangeValueProvider, IRangeValueProvider_Impl, is_range_value_pattern_supported, (
        (UIA_RangeValueValuePropertyId, Value, numeric_value, f64),
        (UIA_RangeValueIsReadOnlyPropertyId, IsReadOnly, is_read_only, BOOL),
        (UIA_RangeValueMinimumPropertyId, Minimum, min_numeric_value, f64),
        (UIA_RangeValueMaximumPropertyId, Maximum, max_numeric_value, f64),
        (UIA_RangeValueSmallChangePropertyId, SmallChange, numeric_value_step, f64),
        (UIA_RangeValueLargeChangePropertyId, LargeChange, numeric_value_jump, f64)
    ), (
        fn SetValue(&self, value: f64) -> Result<()> {
            self.do_action(|| {
                (Action::SetValue, Some(ActionData::NumericValue(value)))
            })
        }
    )),
    (UIA_ScrollPatternId, IScrollProvider, IScrollProvider_Impl, is_scroll_pattern_supported, (
        (UIA_ScrollHorizontalScrollPercentPropertyId, HorizontalScrollPercent, horizontal_scroll_percent, f64),
        (UIA_ScrollVerticalScrollPercentPropertyId, VerticalScrollPercent, vertical_scroll_percent, f64),
        (UIA_ScrollHorizontalViewSizePropertyId, HorizontalViewSize, horizontal_view_size, f64),
        (UIA_ScrollVerticalViewSizePropertyId, VerticalViewSize, vertical_view_size, f64),
        (UIA_ScrollHorizontallyScrollablePropertyId, HorizontallyScrollable, is_horizontally_scrollable, BOOL),
        (UIA_ScrollVerticallyScrollablePropertyId, VerticallyScrollable, is_vertically_scrollable, BOOL)
    ), (
        fn Scroll(&self, horizontal_amount: ScrollAmount, vertical_amount: ScrollAmount) -> Result<()> {
            self.scroll(horizontal_amount, vertical_amount)
        },

        fn SetScrollPercent(&self, horizontal_percent: f64, vertical_percent: f64) -> Result<()> {
            self.set_scroll_percent(horizontal_percent, vertical_percent)
        }
    )),
    (UIA_ScrollItemPatternId, IScrollItemProvider, IScrollItemProvider_Impl, is_scroll_item_pattern_supported, (), (
        fn ScrollIntoView(&self) -> Result<()> {
            self.do_complex_action(|_node, target_node, target_tree| {
                Ok(Some(ActionRequest {
                    action: Action::ScrollIntoView,
                    target_tree,
                    target_node,
                    data: None,
                }))
            })
        }
    )),
    (UIA_SelectionItemPatternId, ISelectionItemProvider, ISelectionItemProvider_Impl, is_selection_item_pattern_supported, (), (
        fn IsSelected(&self) -> Result<BOOL> {
            self.resolve(|node| {
                let mut buffer = StringBuffer::acquire();
                let wrapper = NodeWrapper {
                    node: &node,
                    string_buffer: &mut buffer,
                };
                Ok(wrapper.is_selected().into())
            })
        },

        fn Select(&self) -> Result<()> {
            self.set_selected(true)
        },

        fn AddToSelection(&self) -> Result<()> {
            self.set_selected(true)
        },

        fn RemoveFromSelection(&self) -> Result<()> {
            self.set_selected(false)
        },

        fn SelectionContainer(&self) -> Result<IRawElementProviderSimple> {
            self.resolve_with_context(|node, context| {
                if let Some(container) = node.selection_container(&filter) {
                    Ok(context.get_or_create_platform_node(container.id()).into_interface())
                } else {
                    Err(E_FAIL.into())
                }
            })
        }
    )),
    (UIA_SelectionPatternId, ISelectionProvider, ISelectionProvider_Impl, is_selection_pattern_supported, (
        (UIA_SelectionCanSelectMultiplePropertyId, CanSelectMultiple, is_multiselectable, BOOL),
        (UIA_SelectionIsSelectionRequiredPropertyId, IsSelectionRequired, is_required, BOOL)
    ), (
        fn GetSelection(&self) -> Result<*mut SAFEARRAY> {
            self.resolve_with_context(|node, context| {
                let selection: Vec<_> = node
                    .items(&filter)
                    .filter(|item| item.is_selected() == Some(true))
                    .map(|item| context.get_or_create_platform_node(item.id()).into_interface::<IRawElementProviderSimple>())
                    .filter_map(|item| item.cast::<IUnknown>().ok())
                    .collect();
                Ok(safe_array_from_com_slice(&selection))
            })
        }
    )),
    (UIA_TextPatternId, ITextProvider, ITextProvider_Impl, is_text_pattern_supported, (), (
        fn GetSelection(&self) -> Result<*mut SAFEARRAY> {
            if let Some(range) = self.long_range(|_, s| (s.anchor.character_index, s.focus.character_index))? {
                return Ok(safe_array_from_com_slice(&[range.cast::<IUnknown>()?]));
            }
            self.resolve_for_text_pattern(|node| {
                if let Some(range) = node.text_selection() {
                    let platform_range: ITextRangeProvider = PlatformTextRange::new(&self.context, range).into();
                    let iunknown: IUnknown = platform_range.cast()?;
                    Ok(safe_array_from_com_slice(&[iunknown]))
                } else {
                    Ok(std::ptr::null_mut())
                }
            })
        },

        fn GetVisibleRanges(&self) -> Result<*mut SAFEARRAY> {
            // TBD: Do we need this? The Quorum GUI toolkit, which is our
            // current point of comparison for text functionality,
            // doesn't implement it.
            Ok(std::ptr::null_mut())
        },

        fn RangeFromChild(&self, _child: Ref<IRawElementProviderSimple>) -> Result<ITextRangeProvider> {
            // We don't support embedded objects in text.
            Err(not_implemented())
        },

        fn RangeFromPoint(&self, point: &UiaPoint) -> Result<ITextRangeProvider> {
            let hit = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.resolve_with_context(|node, context| {
                    context.mark_tree_traversed();
                    Ok(long_text(&node).map(|(text, s)| {
                        let client_top_left = context.client_top_left();
                        let pt = Point::new(point.x - client_top_left.x, point.y - client_top_left.y);
                        let pt = node.transform().inverse() * pt;
                        let at = byte_at_point(&node, text, pt, false).unwrap_or_else(|| text.clamp(s.focus.character_index));
                        PlatformTextRange::new_long(&self.context, node.id(), at, at).into()
                    }))
                })
            }))
            .unwrap_or_else(|_| Err(element_not_available()))?;
            if let Some(range) = hit {
                return Ok(range);
            }
            self.resolve_with_context_for_text_pattern(|node, context| {
                let client_top_left = context.client_top_left();
                let point = Point::new(point.x - client_top_left.x, point.y - client_top_left.y);
                let point = node.transform().inverse() * point;
                let pos = node.text_position_at_point(point);
                let range = pos.to_degenerate_range();
                Ok(PlatformTextRange::new(&self.context, range).into())
            })
        },

        fn DocumentRange(&self) -> Result<ITextRangeProvider> {
            if let Some(range) = self.long_range(|text, _| (0, text.len()))? {
                return Ok(range);
            }
            self.resolve_for_text_pattern(|node| {
                let range = node.document_range();
                Ok(PlatformTextRange::new(&self.context, range).into())
            })
        },

        fn SupportedTextSelection(&self) -> Result<SupportedTextSelection> {
            if self.long_range(|_, _| (0, 0))?.is_some() {
                return Ok(SupportedTextSelection_Single);
            }
            self.resolve_for_text_pattern(|node| {
                if node.has_text_selection() {
                    Ok(SupportedTextSelection_Single)
                } else {
                    Ok(SupportedTextSelection_None)
                }
            })
        }
    )),
    (UIA_TextPattern2Id, ITextProvider2, ITextProvider2_Impl, is_text_pattern_supported, (), (
        fn RangeFromAnnotation(&self, _annotation: Ref<IRawElementProviderSimple>) -> Result<ITextRangeProvider> {
            Err(not_supported())
        },

        fn GetCaretRange(&self, is_active: *mut BOOL) -> Result<ITextRangeProvider> {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let long_caret = self.resolve_with_context(|node, context| {
                    context.mark_tree_traversed();
                    Ok(long_text(&node).map(|(text, s)| {
                        if !is_active.is_null() {
                            unsafe { *is_active = node.is_focused().into() };
                        }
                        let at = text.clamp(s.focus.character_index);
                        PlatformTextRange::new_long(&self.context, node.id(), at, at).into()
                    }))
                })?;
                if let Some(range) = long_caret {
                    return Ok(range);
                }
                self.resolve_for_text_pattern(|node| {
                    if !is_active.is_null() {
                        unsafe { *is_active = node.is_focused().into() };
                    }
                    let pos = node.text_selection_focus().unwrap_or_else(|| node.document_start());
                    Ok(PlatformTextRange::new(&self.context, pos.to_degenerate_range()).into())
                })
            }))
            .unwrap_or_else(|_| Err(element_not_available()))
        }
    )),
    (UIA_ExpandCollapsePatternId, IExpandCollapseProvider, IExpandCollapseProvider_Impl, is_expand_collapse_pattern_supported, (
        (UIA_ExpandCollapseExpandCollapseStatePropertyId, ExpandCollapseState, expand_collapse_state, ExpandCollapseState)
    ), (
        fn Expand(&self) -> Result<()> {
            self.set_expanded(true)
        },

        fn Collapse(&self) -> Result<()> {
            self.set_expanded(false)
        }
    )),
    (UIA_WindowPatternId, IWindowProvider, IWindowProvider_Impl, is_window_pattern_supported, (
        (UIA_WindowIsModalPropertyId, IsModal, is_modal, BOOL)
    ), (
        fn SetVisualState(&self, _: WindowVisualState) -> Result<()> {
            Err(invalid_operation())
        },

        fn Close(&self) -> Result<()> {
            Err(not_supported())
        },

        fn WaitForInputIdle(&self, _: i32) -> Result<BOOL> {
            Err(not_supported())
        },

        fn CanMaximize(&self) -> Result<BOOL> {
            Err(not_supported())
        },

        fn CanMinimize(&self) -> Result<BOOL> {
            Err(not_supported())
        },

        fn WindowVisualState(&self) -> Result<WindowVisualState> {
            Err(not_supported())
        },

        fn WindowInteractionState(&self) -> Result<WindowInteractionState> {
            Ok(WindowInteractionState_ReadyForUserInteraction)
        },

        fn IsTopmost(&self) -> Result<BOOL> {
            Err(not_supported())
        }
    ))
}

// Ensures that `PlatformNode` is actually safe to use in the free-threaded
// manner that we advertise via `ProviderOptions`.
#[test]
fn platform_node_impl_send_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<PlatformNode>();
}

#[test]
fn item_size_of_set_overrides_container_without_leaking_onto_containers() {
    use accesskit::{Node, TreeInfo, TreeUpdate};
    use accesskit_consumer::Tree;

    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1), NodeId(6), NodeId(8), NodeId(10)]);

    let mut tree = Node::new(Role::Tree);
    tree.set_author_id("tree");
    tree.set_size_of_set(2);
    tree.set_children(vec![NodeId(2), NodeId(3)]);

    let mut level1 = Node::new(Role::TreeItem);
    level1.set_author_id("level1");
    level1.set_level(0);
    level1.set_position_in_set(0);
    level1.set_size_of_set(2);

    let mut level2 = Node::new(Role::TreeItem);
    level2.set_author_id("level2");
    level2.set_level(1);
    level2.set_position_in_set(2);
    level2.set_size_of_set(3);

    let mut listbox = Node::new(Role::ListBox);
    listbox.set_author_id("listbox");
    listbox.set_size_of_set(4);
    listbox.set_children(vec![NodeId(7)]);

    let mut option = Node::new(Role::ListBoxOption);
    option.set_author_id("option");
    option.set_position_in_set(1);

    let mut treegrid = Node::new(Role::TreeGrid);
    treegrid.set_author_id("treegrid");
    treegrid.set_size_of_set(2);
    treegrid.set_children(vec![NodeId(9)]);

    let mut row = Node::new(Role::Row);
    row.set_author_id("row");
    row.set_level(1);
    row.set_position_in_set(0);
    row.set_size_of_set(5);

    let mut group = Node::new(Role::Group);
    group.set_author_id("group");
    group.set_size_of_set(3);

    let update = TreeUpdate {
        nodes: vec![
            (NodeId(0), root),
            (NodeId(1), tree),
            (NodeId(2), level1),
            (NodeId(3), level2),
            (NodeId(6), listbox),
            (NodeId(7), option),
            (NodeId(8), treegrid),
            (NodeId(9), row),
            (NodeId(10), group),
        ],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(0),
    };
    let t = Tree::new(update, false);
    fn find<'a>(node: NodeRef<'a>, key: &str) -> Option<NodeRef<'a>> {
        if node.author_id() == Some(key) {
            return Some(node);
        }
        node.children().find_map(|c| find(c, key))
    }
    let size_of = |key: &str| {
        let node = find(t.state().root(), key).unwrap();
        let mut buf = Vec::new();
        NodeWrapper { node: &node, string_buffer: &mut buf }.size_of_set()
    };

    assert_eq!(size_of("tree"), None, "tree container must not report its own children count");
    assert_eq!(size_of("level1"), Some(2), "level-1 treeitem reads its own size");
    assert_eq!(size_of("level2"), Some(3), "level-2 treeitem overrides the tree container's size");
    assert_eq!(size_of("listbox"), None, "listbox container must not report its own children count");
    assert_eq!(size_of("option"), Some(4), "unlevelled option falls back to container size");
    assert_eq!(size_of("treegrid"), None, "treegrid container must not report its own children count");
    assert_eq!(size_of("row"), Some(5), "levelled treegrid row reads its own size");
    assert_eq!(size_of("group"), None, "group container must not report its own children count");
}

#[cfg(test)]
mod table_tests {
    use super::*;
    use accesskit::{Node, TreeInfo, TreeUpdate};
    use crate::{context::ActionHandlerNoMut, window_handle::WindowHandle};
    use windows::Win32::System::Ole::{
        SafeArrayDestroy, SafeArrayGetElement, SafeArrayGetLBound, SafeArrayGetUBound,
    };

    struct DummyActionHandler;

    impl ActionHandlerNoMut for DummyActionHandler {
        fn do_action(&self, _request: ActionRequest) {}
    }

    fn make_context(nodes: Vec<(NodeId, Node)>) -> Arc<Context> {
        let update = TreeUpdate {
            nodes,
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
        };
        let tree = Tree::new(update, false);
        Context::new(
            WindowHandle(HWND::default()),
            tree,
            Arc::new(DummyActionHandler),
            false,
        )
    }

    fn find_id(context: &Arc<Context>, key: &str) -> FullNodeId {
        fn find<'a>(node: NodeRef<'a>, key: &str) -> Option<FullNodeId> {
            if node.author_id() == Some(key) {
                return Some(node.id());
            }
            node.children().find_map(|c| find(c, key))
        }
        let tree = context.read_tree();
        find(tree.state().root(), key).unwrap_or_else(|| panic!("missing node {key}"))
    }

    fn provider_for(context: &Arc<Context>, key: &str) -> IRawElementProviderSimple {
        let id = find_id(context, key);
        context.get_or_create_platform_node(id).into_interface()
    }

    fn unpack_provider_ids(sa: *mut SAFEARRAY) -> Vec<String> {
        assert!(!sa.is_null(), "SAFEARRAY pointer must not be null");
        let mut ids = Vec::new();
        // SAFETY: `sa` is a 1D VT_UNKNOWN SAFEARRAY returned by `safe_array_from_com_slice`.
        let result = unsafe {
            let lbound = SafeArrayGetLBound(sa, 1);
            let ubound = SafeArrayGetUBound(sa, 1);
            let items_res = lbound.and_then(|lb| {
                ubound.and_then(|ub| {
                    for i in lb..=ub {
                        let mut raw: *mut core::ffi::c_void = std::ptr::null_mut();
                        SafeArrayGetElement(sa, &i, (&mut raw as *mut *mut core::ffi::c_void).cast())?;
                        assert!(!raw.is_null(), "SAFEARRAY element {i} must not be null");
                        // SafeArrayGetElement AddRefs the VT_UNKNOWN pointer; IUnknown::from_raw adopts it.
                        let unk = IUnknown::from_raw(raw);
                        let simple: IRawElementProviderSimple = unk.cast()?;
                        let val = simple.GetPropertyValue(UIA_AutomationIdPropertyId)?;
                        assert_eq!(val.vt(), VT_BSTR);
                        let bstr: &BSTR = &*val.Anonymous.Anonymous.Anonymous.bstrVal;
                        ids.push(bstr.to_string());
                    }
                    Ok(())
                })
            });
            let destroy_res = SafeArrayDestroy(sa);
            items_res.and(destroy_res)
        };
        result.expect("unpack provider SAFEARRAY");
        ids
    }

    fn cell_node(
        role: Role,
        key: &str,
        row: Option<usize>,
        col: usize,
        row_span: Option<usize>,
        col_span: Option<usize>,
    ) -> Node {
        let mut n = Node::new(role);
        n.set_author_id(key);
        if let Some(r) = row {
            n.set_row_index(r);
        }
        n.set_column_index(col);
        if let Some(rs) = row_span {
            n.set_row_span(rs);
        }
        if let Some(cs) = col_span {
            n.set_column_span(cs);
        }
        n
    }

    #[test]
    fn regular_table_exposes_table_and_table_item_patterns_and_headers() {
        let mut root = Node::new(Role::Window);
        root.set_children(vec![NodeId(1)]);

        let mut table = Node::new(Role::Table);
        table.set_author_id("table");
        table.set_row_count(3);
        table.set_column_count(3);
        table.set_children(vec![NodeId(2), NodeId(3)]);

        let mut thead = Node::new(Role::RowGroup);
        thead.set_children(vec![NodeId(4)]);
        let mut tbody = Node::new(Role::RowGroup);
        tbody.set_children(vec![NodeId(5), NodeId(6)]);

        // Row indices set on Role::Row to verify `cell_row` inheritance for headers and cells.
        let mut row0 = Node::new(Role::Row);
        row0.set_row_index(0);
        row0.set_children(vec![NodeId(10), NodeId(11), NodeId(12)]);

        let mut row1 = Node::new(Role::Row);
        row1.set_row_index(1);
        row1.set_children(vec![NodeId(13), NodeId(14), NodeId(15)]);

        let mut row2 = Node::new(Role::Row);
        row2.set_row_index(2);
        row2.set_children(vec![NodeId(16), NodeId(17), NodeId(18)]);

        let context = make_context(vec![
            (NodeId(0), root),
            (NodeId(1), table),
            (NodeId(2), thead),
            (NodeId(3), tbody),
            (NodeId(4), row0),
            (NodeId(5), row1),
            (NodeId(6), row2),
            (NodeId(10), cell_node(Role::ColumnHeader, "ch_item", None, 0, None, None)),
            (NodeId(11), cell_node(Role::ColumnHeader, "ch_qty", None, 1, None, None)),
            (NodeId(12), cell_node(Role::ColumnHeader, "ch_price", None, 2, None, None)),
            (NodeId(13), cell_node(Role::RowHeader, "rh_apples", None, 0, None, None)),
            (NodeId(14), cell_node(Role::Cell, "c_apples_qty", None, 1, None, None)),
            (NodeId(15), cell_node(Role::Cell, "c_apples_price", None, 2, None, None)),
            (NodeId(16), cell_node(Role::RowHeader, "rh_bananas", None, 0, None, None)),
            (NodeId(17), cell_node(Role::Cell, "c_bananas_qty", None, 1, None, None)),
            (NodeId(18), cell_node(Role::Cell, "c_bananas_price", None, 2, None, None)),
        ]);

        let table_el = provider_for(&context, "table");
        let table_pat: ITableProvider = unsafe { table_el.GetPatternProvider(UIA_TablePatternId) }
            .expect("table must expose UIA_TablePatternId")
            .cast()
            .expect("cast to ITableProvider");
        assert_eq!(
            unsafe { table_el.GetPatternProvider(UIA_TableItemPatternId) },
            Err(Error::empty()),
            "table container must not expose UIA_TableItemPatternId"
        );
        assert_eq!(
            unsafe { table_pat.RowOrColumnMajor() }.unwrap(),
            RowOrColumnMajor_RowMajor
        );
        assert_eq!(
            unpack_provider_ids(unsafe { table_pat.GetColumnHeaders() }.unwrap()),
            vec!["ch_item", "ch_qty", "ch_price"]
        );
        assert_eq!(
            unpack_provider_ids(unsafe { table_pat.GetRowHeaders() }.unwrap()),
            vec!["rh_apples", "rh_bananas"]
        );

        let cell_el = provider_for(&context, "c_apples_qty");
        assert_eq!(
            unsafe { cell_el.GetPatternProvider(UIA_TablePatternId) },
            Err(Error::empty()),
            "cell must not expose UIA_TablePatternId"
        );
        let cell_pat: ITableItemProvider = unsafe { cell_el.GetPatternProvider(UIA_TableItemPatternId) }
            .expect("cell must expose UIA_TableItemPatternId")
            .cast()
            .expect("cast to ITableItemProvider");
        assert_eq!(
            unpack_provider_ids(unsafe { cell_pat.GetColumnHeaderItems() }.unwrap()),
            vec!["ch_qty"]
        );
        assert_eq!(
            unpack_provider_ids(unsafe { cell_pat.GetRowHeaderItems() }.unwrap()),
            vec!["rh_apples"]
        );

        let cell2_pat: ITableItemProvider =
            unsafe { provider_for(&context, "c_bananas_price").GetPatternProvider(UIA_TableItemPatternId) }
                .unwrap()
                .cast()
                .unwrap();
        assert_eq!(
            unpack_provider_ids(unsafe { cell2_pat.GetColumnHeaderItems() }.unwrap()),
            vec!["ch_price"]
        );
        assert_eq!(
            unpack_provider_ids(unsafe { cell2_pat.GetRowHeaderItems() }.unwrap()),
            vec!["rh_bananas"]
        );

        // Header cells themselves exclude self; row headers still report their column header.
        let ch_pat: ITableItemProvider =
            unsafe { provider_for(&context, "ch_qty").GetPatternProvider(UIA_TableItemPatternId) }
                .unwrap()
                .cast()
                .unwrap();
        assert!(unpack_provider_ids(unsafe { ch_pat.GetColumnHeaderItems() }.unwrap()).is_empty());
        assert!(unpack_provider_ids(unsafe { ch_pat.GetRowHeaderItems() }.unwrap()).is_empty());

        let rh_pat: ITableItemProvider =
            unsafe { provider_for(&context, "rh_apples").GetPatternProvider(UIA_TableItemPatternId) }
                .unwrap()
                .cast()
                .unwrap();
        assert_eq!(
            unpack_provider_ids(unsafe { rh_pat.GetColumnHeaderItems() }.unwrap()),
            vec!["ch_item"]
        );
        assert!(unpack_provider_ids(unsafe { rh_pat.GetRowHeaderItems() }.unwrap()).is_empty());
    }

    #[test]
    fn spanning_headers_and_spanning_cells_match_overlapping_ranges() {
        let mut root = Node::new(Role::Window);
        root.set_children(vec![NodeId(1)]);

        let mut grid = Node::new(Role::Grid);
        grid.set_author_id("grid");
        grid.set_row_count(4);
        grid.set_column_count(3);
        grid.set_children(vec![NodeId(2), NodeId(3), NodeId(4), NodeId(5)]);

        let mut r0 = Node::new(Role::Row);
        r0.set_children(vec![NodeId(10), NodeId(11)]);
        let mut r1 = Node::new(Role::Row);
        r1.set_children(vec![NodeId(12), NodeId(13)]);
        let mut r2 = Node::new(Role::Row);
        r2.set_children(vec![NodeId(14), NodeId(15), NodeId(16)]);
        let mut r3 = Node::new(Role::Row);
        r3.set_children(vec![NodeId(17)]);

        let context = make_context(vec![
            (NodeId(0), root),
            (NodeId(1), grid),
            (NodeId(2), r0),
            (NodeId(3), r1),
            (NodeId(4), r2),
            (NodeId(5), r3),
            (NodeId(10), cell_node(Role::ColumnHeader, "ch_metric", Some(0), 0, Some(2), None)),
            (NodeId(11), cell_node(Role::ColumnHeader, "ch_q1", Some(0), 1, None, Some(2))),
            (NodeId(12), cell_node(Role::ColumnHeader, "ch_jan", Some(1), 1, None, None)),
            (NodeId(13), cell_node(Role::ColumnHeader, "ch_feb", Some(1), 2, None, None)),
            (NodeId(14), cell_node(Role::RowHeader, "rh_sales", Some(2), 0, Some(2), None)),
            (NodeId(15), cell_node(Role::GridCell, "c_jan", Some(2), 1, None, None)),
            (NodeId(16), cell_node(Role::GridCell, "c_feb", Some(2), 2, None, None)),
            (NodeId(17), cell_node(Role::GridCell, "c_total", Some(3), 1, None, Some(2))),
        ]);

        let grid_pat: ITableProvider =
            unsafe { provider_for(&context, "grid").GetPatternProvider(UIA_TablePatternId) }
                .unwrap()
                .cast()
                .unwrap();
        assert_eq!(
            unpack_provider_ids(unsafe { grid_pat.GetColumnHeaders() }.unwrap()),
            vec!["ch_metric", "ch_q1", "ch_jan", "ch_feb"]
        );
        assert_eq!(
            unpack_provider_ids(unsafe { grid_pat.GetRowHeaders() }.unwrap()),
            vec!["rh_sales"]
        );

        let c_jan: ITableItemProvider =
            unsafe { provider_for(&context, "c_jan").GetPatternProvider(UIA_TableItemPatternId) }
                .unwrap()
                .cast()
                .unwrap();
        assert_eq!(
            unpack_provider_ids(unsafe { c_jan.GetColumnHeaderItems() }.unwrap()),
            vec!["ch_q1", "ch_jan"]
        );
        assert_eq!(
            unpack_provider_ids(unsafe { c_jan.GetRowHeaderItems() }.unwrap()),
            vec!["rh_sales"]
        );

        let c_feb: ITableItemProvider =
            unsafe { provider_for(&context, "c_feb").GetPatternProvider(UIA_TableItemPatternId) }
                .unwrap()
                .cast()
                .unwrap();
        assert_eq!(
            unpack_provider_ids(unsafe { c_feb.GetColumnHeaderItems() }.unwrap()),
            vec!["ch_q1", "ch_feb"]
        );
        assert_eq!(
            unpack_provider_ids(unsafe { c_feb.GetRowHeaderItems() }.unwrap()),
            vec!["rh_sales"]
        );

        let c_total: ITableItemProvider =
            unsafe { provider_for(&context, "c_total").GetPatternProvider(UIA_TableItemPatternId) }
                .unwrap()
                .cast()
                .unwrap();
        assert_eq!(
            unpack_provider_ids(unsafe { c_total.GetColumnHeaderItems() }.unwrap()),
            vec!["ch_q1", "ch_jan", "ch_feb"]
        );
        assert_eq!(
            unpack_provider_ids(unsafe { c_total.GetRowHeaderItems() }.unwrap()),
            vec!["rh_sales"]
        );

        // Sub-header reports its spanning parent group header; group header reports neither self nor sub-headers.
        let ch_jan: ITableItemProvider =
            unsafe { provider_for(&context, "ch_jan").GetPatternProvider(UIA_TableItemPatternId) }
                .unwrap()
                .cast()
                .unwrap();
        assert_eq!(
            unpack_provider_ids(unsafe { ch_jan.GetColumnHeaderItems() }.unwrap()),
            vec!["ch_q1"]
        );

        let ch_q1: ITableItemProvider =
            unsafe { provider_for(&context, "ch_q1").GetPatternProvider(UIA_TableItemPatternId) }
                .unwrap()
                .cast()
                .unwrap();
        assert!(unpack_provider_ids(unsafe { ch_q1.GetColumnHeaderItems() }.unwrap()).is_empty());
    }

    #[test]
    fn treegrid_nested_table_and_non_table_nodes() {
        let mut root = Node::new(Role::Window);
        root.set_children(vec![NodeId(1), NodeId(20), NodeId(30), NodeId(31)]);

        // Outer TreeGrid containing a nested Table inside one of its cells.
        let mut outer = Node::new(Role::TreeGrid);
        outer.set_author_id("outer_treegrid");
        outer.set_row_count(2);
        outer.set_column_count(2);
        outer.set_children(vec![NodeId(2), NodeId(3)]);

        let mut outer_r0 = Node::new(Role::Row);
        outer_r0.set_children(vec![NodeId(4)]);
        let mut outer_r1 = Node::new(Role::Row);
        outer_r1.set_children(vec![NodeId(5), NodeId(6)]);

        let mut outer_cell = cell_node(Role::Cell, "outer_cell", Some(1), 1, None, None);
        outer_cell.set_children(vec![NodeId(10)]);

        let mut inner = Node::new(Role::Table);
        inner.set_author_id("inner_table");
        inner.set_row_count(2);
        inner.set_column_count(2);
        inner.set_children(vec![NodeId(11), NodeId(12)]);

        let mut inner_r0 = Node::new(Role::Row);
        inner_r0.set_children(vec![NodeId(13)]);
        let mut inner_r1 = Node::new(Role::Row);
        inner_r1.set_children(vec![NodeId(14), NodeId(15)]);

        // Table without row/column counts must not expose Table or TableItem patterns.
        let mut uncounted_table = Node::new(Role::Table);
        uncounted_table.set_author_id("uncounted_table");
        uncounted_table.set_children(vec![NodeId(21)]);

        let mut button = Node::new(Role::Button);
        button.set_author_id("btn");

        let context = make_context(vec![
            (NodeId(0), root),
            (NodeId(1), outer),
            (NodeId(2), outer_r0),
            (NodeId(3), outer_r1),
            (NodeId(4), cell_node(Role::ColumnHeader, "outer_ch", Some(0), 1, None, None)),
            (NodeId(5), cell_node(Role::RowHeader, "outer_rh", Some(1), 0, None, None)),
            (NodeId(6), outer_cell),
            (NodeId(10), inner),
            (NodeId(11), inner_r0),
            (NodeId(12), inner_r1),
            (NodeId(13), cell_node(Role::ColumnHeader, "inner_ch", Some(0), 1, None, None)),
            (NodeId(14), cell_node(Role::RowHeader, "inner_rh", Some(1), 0, None, None)),
            (NodeId(15), cell_node(Role::Cell, "inner_cell", Some(1), 1, None, None)),
            (NodeId(20), uncounted_table),
            (NodeId(21), cell_node(Role::Cell, "uncounted_cell", Some(0), 0, None, None)),
            (NodeId(30), button),
            (NodeId(31), cell_node(Role::Cell, "orphan_cell", Some(0), 0, None, None)),
        ]);

        let outer_pat: ITableProvider =
            unsafe { provider_for(&context, "outer_treegrid").GetPatternProvider(UIA_TablePatternId) }
                .unwrap()
                .cast()
                .unwrap();
        assert_eq!(
            unpack_provider_ids(unsafe { outer_pat.GetColumnHeaders() }.unwrap()),
            vec!["outer_ch"]
        );
        assert_eq!(
            unpack_provider_ids(unsafe { outer_pat.GetRowHeaders() }.unwrap()),
            vec!["outer_rh"]
        );

        let inner_pat: ITableProvider =
            unsafe { provider_for(&context, "inner_table").GetPatternProvider(UIA_TablePatternId) }
                .unwrap()
                .cast()
                .unwrap();
        assert_eq!(
            unpack_provider_ids(unsafe { inner_pat.GetColumnHeaders() }.unwrap()),
            vec!["inner_ch"]
        );
        assert_eq!(
            unpack_provider_ids(unsafe { inner_pat.GetRowHeaders() }.unwrap()),
            vec!["inner_rh"]
        );

        let inner_cell_pat: ITableItemProvider =
            unsafe { provider_for(&context, "inner_cell").GetPatternProvider(UIA_TableItemPatternId) }
                .unwrap()
                .cast()
                .unwrap();
        assert_eq!(
            unpack_provider_ids(unsafe { inner_cell_pat.GetColumnHeaderItems() }.unwrap()),
            vec!["inner_ch"]
        );
        assert_eq!(
            unpack_provider_ids(unsafe { inner_cell_pat.GetRowHeaderItems() }.unwrap()),
            vec!["inner_rh"]
        );

        for key in ["uncounted_table", "uncounted_cell", "btn", "orphan_cell"] {
            let el = provider_for(&context, key);
            assert_eq!(
                unsafe { el.GetPatternProvider(UIA_TablePatternId) },
                Err(Error::empty()),
                "{key} must not expose UIA_TablePatternId"
            );
            assert_eq!(
                unsafe { el.GetPatternProvider(UIA_TableItemPatternId) },
                Err(Error::empty()),
                "{key} must not expose UIA_TableItemPatternId"
            );
        }
    }

    #[test]
    fn disconnected_context_returns_element_not_available() {
        let mut root = Node::new(Role::Window);
        root.set_children(vec![NodeId(1)]);

        let mut table = Node::new(Role::Table);
        table.set_author_id("t");
        table.set_row_count(1);
        table.set_column_count(1);
        table.set_children(vec![NodeId(2)]);

        let context = make_context(vec![
            (NodeId(0), root),
            (NodeId(1), table),
            (NodeId(2), cell_node(Role::Cell, "c", Some(0), 0, None, None)),
        ]);

        let table_pat: ITableProvider =
            unsafe { provider_for(&context, "t").GetPatternProvider(UIA_TablePatternId) }
                .unwrap()
                .cast()
                .unwrap();
        let cell_pat: ITableItemProvider =
            unsafe { provider_for(&context, "c").GetPatternProvider(UIA_TableItemPatternId) }
                .unwrap()
                .cast()
                .unwrap();

        context.mark_disconnected();

        assert_eq!(unsafe { table_pat.RowOrColumnMajor() }, Err(element_not_available()));
        assert_eq!(unsafe { table_pat.GetColumnHeaders() }, Err(element_not_available()));
        assert_eq!(unsafe { table_pat.GetRowHeaders() }, Err(element_not_available()));
        assert_eq!(unsafe { cell_pat.GetColumnHeaderItems() }, Err(element_not_available()));
        assert_eq!(unsafe { cell_pat.GetRowHeaderItems() }, Err(element_not_available()));
    }

    #[test]
    fn ranges_overlap_handles_edge_spans_without_overflow() {
        assert!(ranges_overlap(1, 1, 1, 1));
        assert!(!ranges_overlap(1, 1, 0, 1));
        assert!(!ranges_overlap(1, 1, 2, 1));
        assert!(ranges_overlap(1, 2, 2, 2));
        assert!(!ranges_overlap(1, 2, 3, 2));
        assert!(ranges_overlap(usize::MAX, 2, usize::MAX, 1));
        assert!(ranges_overlap(0, 0, 0, 1));
    }
}

#[cfg(test)]
mod scroll_tests {
    use super::*;
    use accesskit::{Node, Rect, TreeInfo, TreeUpdate};
    use crate::{
        context::{ActionBatchHandler, ActionHandlerNoMut, ScrollOffsetHandler},
        window_handle::WindowHandle,
    };
    use std::sync::Mutex;

    struct RecordingActions(Arc<Mutex<Vec<ActionRequest>>>);

    impl ActionHandlerNoMut for RecordingActions {
        fn do_action(&self, request: ActionRequest) {
            self.0.lock().unwrap().push(request);
        }
    }

    fn make_context(nodes: Vec<(NodeId, Node)>) -> (Arc<Context>, Arc<Mutex<Vec<ActionRequest>>>) {
        let actions = Arc::new(Mutex::new(Vec::new()));
        let update = TreeUpdate {
            nodes,
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
        };
        let tree = Tree::new(update, false);
        let ctx = Context::new(
            WindowHandle(HWND::default()),
            tree,
            Arc::new(RecordingActions(Arc::clone(&actions))),
            false,
        );
        (ctx, actions)
    }

    fn make_context_with_partial(
        nodes: Vec<(NodeId, Node)>,
    ) -> (
        Arc<Context>,
        Arc<Mutex<Vec<ActionRequest>>>,
        Arc<Mutex<Vec<PartialScrollOffset>>>,
    ) {
        let actions = Arc::new(Mutex::new(Vec::new()));
        let partials = Arc::new(Mutex::new(Vec::new()));
        let partials_cb = Arc::clone(&partials);
        let update = TreeUpdate {
            nodes,
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
        };
        let tree = Tree::new(update, false);
        let ctx = Context::new_with_handlers(
            WindowHandle(HWND::default()),
            tree,
            Arc::new(RecordingActions(Arc::clone(&actions))),
            Some(ScrollOffsetHandler::new(move |offset| {
                partials_cb.lock().unwrap().push(offset);
            })),
            None,
            false,
        );
        (ctx, actions, partials)
    }

    fn make_context_with_batch(
        nodes: Vec<(NodeId, Node)>,
    ) -> (
        Arc<Context>,
        Arc<Mutex<Vec<ActionRequest>>>,
        Arc<Mutex<Vec<Vec<ActionRequest>>>>,
    ) {
        let actions = Arc::new(Mutex::new(Vec::new()));
        let batches = Arc::new(Mutex::new(Vec::new()));
        let batches_cb = Arc::clone(&batches);
        let update = TreeUpdate {
            nodes,
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
        };
        let tree = Tree::new(update, false);
        let ctx = Context::new_with_handlers(
            WindowHandle(HWND::default()),
            tree,
            Arc::new(RecordingActions(Arc::clone(&actions))),
            None,
            Some(ActionBatchHandler::new(move |requests| {
                batches_cb.lock().unwrap().push(requests);
            })),
            false,
        );
        (ctx, actions, batches)
    }

    fn find_id(context: &Arc<Context>, key: &str) -> FullNodeId {
        fn find<'a>(node: NodeRef<'a>, key: &str) -> Option<FullNodeId> {
            if node.author_id() == Some(key) {
                return Some(node.id());
            }
            node.children().find_map(|c| find(c, key))
        }
        let tree = context.read_tree();
        find(tree.state().root(), key).unwrap_or_else(|| panic!("missing node {key}"))
    }

    fn provider_for(context: &Arc<Context>, key: &str) -> IRawElementProviderSimple {
        let id = find_id(context, key);
        context.get_or_create_platform_node(id).into_interface()
    }

    fn scroll_pattern(context: &Arc<Context>, key: &str) -> IScrollProvider {
        unsafe { provider_for(context, key).GetPatternProvider(UIA_ScrollPatternId) }
            .unwrap_or_else(|e| panic!("{key} must expose UIA_ScrollPatternId: {e:?}"))
            .cast()
            .expect("cast to IScrollProvider")
    }

    fn variant_f64(val: &VARIANT) -> f64 {
        assert_eq!(val.vt(), VT_R8);
        // SAFETY: `vt()` was just verified to be `VT_R8`.
        unsafe { val.Anonymous.Anonymous.Anonymous.dblVal }
    }

    fn variant_bool(val: &VARIANT) -> bool {
        assert_eq!(val.vt(), VT_BOOL);
        // SAFETY: `vt()` was just verified to be `VT_BOOL`.
        unsafe { val.Anonymous.Anonymous.Anonymous.boolVal.0 != 0 }
    }

    #[test]
    fn scroll_view_exposes_properties_and_dispatches_scroll_and_set_scroll_percent() {
        let mut root = Node::new(Role::Window);
        root.set_children(vec![
            NodeId(1),
            NodeId(2),
            NodeId(3),
            NodeId(4),
            NodeId(5),
            NodeId(6),
            NodeId(7),
            NodeId(8),
            NodeId(9),
        ]);

        // Vertical-only viewport (200x200 viewport, 1000pt tall -> max 800, 20% view size).
        let mut pane = Node::new(Role::ScrollView);
        pane.set_author_id("pane");
        pane.set_bounds(Rect::new(0.0, 0.0, 200.0, 200.0));
        pane.set_scroll_y(200.0);
        pane.set_scroll_y_min(0.0);
        pane.set_scroll_y_max(800.0);
        pane.add_action(Action::ScrollUp);
        pane.add_action(Action::ScrollDown);
        pane.add_action(Action::SetScrollOffset);

        // Horizontal-only viewport (300x100 viewport, 900pt wide -> max 600, 33.33% view size).
        let mut strip = Node::new(Role::ScrollView);
        strip.set_author_id("strip");
        strip.set_bounds(Rect::new(0.0, 0.0, 300.0, 100.0));
        strip.set_scroll_y(0.0);
        strip.set_scroll_y_min(0.0);
        strip.set_scroll_y_max(0.0);
        strip.set_scroll_x(300.0);
        strip.set_scroll_x_min(0.0);
        strip.set_scroll_x_max(600.0);
        strip.add_action(Action::ScrollUp);
        strip.add_action(Action::ScrollDown);
        strip.add_action(Action::ScrollLeft);
        strip.add_action(Action::ScrollRight);
        strip.add_action(Action::SetScrollOffset);

        // Dual-axis viewport (200x100 viewport, x: 0..=200, y: 0..=400).
        let mut board = Node::new(Role::ScrollView);
        board.set_author_id("board");
        board.set_bounds(Rect::new(0.0, 0.0, 200.0, 100.0));
        board.set_scroll_x(50.0);
        board.set_scroll_x_min(0.0);
        board.set_scroll_x_max(200.0);
        board.set_scroll_y(100.0);
        board.set_scroll_y_min(0.0);
        board.set_scroll_y_max(400.0);
        board.add_action(Action::ScrollUp);
        board.add_action(Action::ScrollDown);
        board.add_action(Action::ScrollLeft);
        board.add_action(Action::ScrollRight);
        board.add_action(Action::SetScrollOffset);

        // Non-overflowing zero-range ScrollView: must NOT expose UIA_ScrollPatternId.
        let mut fits = Node::new(Role::ScrollView);
        fits.set_author_id("fits");
        fits.set_bounds(Rect::new(0.0, 0.0, 200.0, 200.0));
        fits.set_scroll_y(0.0);
        fits.set_scroll_y_min(0.0);
        fits.set_scroll_y_max(0.0);
        fits.add_action(Action::ScrollUp);
        fits.add_action(Action::ScrollDown);
        fits.add_action(Action::SetScrollOffset);

        // Disabled ScrollView.
        let mut disabled = Node::new(Role::ScrollView);
        disabled.set_author_id("disabled");
        disabled.set_disabled();
        disabled.set_scroll_y(0.0);
        disabled.set_scroll_y_min(0.0);
        disabled.set_scroll_y_max(400.0);
        disabled.add_action(Action::ScrollDown);
        disabled.add_action(Action::SetScrollOffset);

        // Scrollable ListBox (non-ScrollView role with overflowing range).
        let mut list = Node::new(Role::ListBox);
        list.set_author_id("list");
        list.set_bounds(Rect::new(0.0, 0.0, 150.0, 100.0));
        list.set_scroll_y(0.0);
        list.set_scroll_y_min(0.0);
        list.set_scroll_y_max(300.0);
        list.add_action(Action::ScrollDown);
        list.add_action(Action::SetScrollOffset);

        // Non-scrollable Button.
        let mut button = Node::new(Role::Button);
        button.set_author_id("btn");

        // Read-only a11y_scroll_y proxy (positive travel range but NO scroll actions).
        let mut ro_proxy = Node::new(Role::GenericContainer);
        ro_proxy.set_author_id("ro_proxy");
        ro_proxy.set_bounds(Rect::new(0.0, 0.0, 200.0, 200.0));
        ro_proxy.set_scroll_y(25.0);
        ro_proxy.set_scroll_y_min(0.0);
        ro_proxy.set_scroll_y_max(400.0);

        // Read-only ScrollView without any scroll actions.
        let mut ro_scrollview = Node::new(Role::ScrollView);
        ro_scrollview.set_author_id("ro_scrollview");
        ro_scrollview.set_bounds(Rect::new(0.0, 0.0, 200.0, 200.0));
        ro_scrollview.set_scroll_y(25.0);
        ro_scrollview.set_scroll_y_min(0.0);
        ro_scrollview.set_scroll_y_max(400.0);

        let (context, actions) = make_context(vec![
            (NodeId(0), root),
            (NodeId(1), pane),
            (NodeId(2), strip),
            (NodeId(3), board),
            (NodeId(4), fits),
            (NodeId(5), disabled),
            (NodeId(6), list),
            (NodeId(7), button),
            (NodeId(8), ro_proxy),
            (NodeId(9), ro_scrollview),
        ]);

        // Plain button, zero-range ScrollView, and read-only scroll proxies do not expose UIA_ScrollPatternId.
        for key in ["btn", "fits", "ro_proxy", "ro_scrollview"] {
            assert_eq!(
                unsafe { provider_for(&context, key).GetPatternProvider(UIA_ScrollPatternId) },
                Err(Error::empty()),
                "{key} must not expose UIA_ScrollPatternId"
            );
        }

        // Vertical pane properties & actions.
        let pane_pat = scroll_pattern(&context, "pane");
        assert_eq!(unsafe { pane_pat.HorizontallyScrollable() }.unwrap(), BOOL::from(false));
        assert_eq!(unsafe { pane_pat.VerticallyScrollable() }.unwrap(), BOOL::from(true));
        assert_eq!(unsafe { pane_pat.HorizontalScrollPercent() }.unwrap(), UIA_ScrollPatternNoScroll);
        assert_eq!(unsafe { pane_pat.VerticalScrollPercent() }.unwrap(), 25.0);
        assert_eq!(unsafe { pane_pat.HorizontalViewSize() }.unwrap(), 100.0);
        assert_eq!(unsafe { pane_pat.VerticalViewSize() }.unwrap(), 20.0);

        unsafe { pane_pat.Scroll(ScrollAmount_NoAmount, ScrollAmount_LargeIncrement) }.unwrap();
        unsafe { pane_pat.Scroll(ScrollAmount_NoAmount, ScrollAmount_SmallDecrement) }.unwrap();
        unsafe { pane_pat.Scroll(ScrollAmount_NoAmount, ScrollAmount_NoAmount) }.unwrap();
        assert_eq!(
            unsafe { pane_pat.Scroll(ScrollAmount_SmallIncrement, ScrollAmount_NoAmount) },
            Err(invalid_operation())
        );
        assert_eq!(
            unsafe { pane_pat.Scroll(ScrollAmount_NoAmount, ScrollAmount(99)) },
            Err(invalid_arg())
        );
        unsafe { pane_pat.SetScrollPercent(UIA_ScrollPatternNoScroll, 75.0) }.unwrap();
        assert_eq!(
            unsafe { pane_pat.SetScrollPercent(50.0, UIA_ScrollPatternNoScroll) },
            Err(invalid_operation())
        );
        assert_eq!(
            unsafe { pane_pat.SetScrollPercent(UIA_ScrollPatternNoScroll, 101.0) },
            Err(invalid_arg())
        );
        assert_eq!(
            unsafe { pane_pat.SetScrollPercent(UIA_ScrollPatternNoScroll, f64::NAN) },
            Err(invalid_arg())
        );

        // Horizontal strip properties & actions.
        let strip_pat = scroll_pattern(&context, "strip");
        assert_eq!(unsafe { strip_pat.HorizontallyScrollable() }.unwrap(), BOOL::from(true));
        assert_eq!(unsafe { strip_pat.VerticallyScrollable() }.unwrap(), BOOL::from(false));
        assert_eq!(unsafe { strip_pat.HorizontalScrollPercent() }.unwrap(), 50.0);
        assert_eq!(unsafe { strip_pat.VerticalScrollPercent() }.unwrap(), UIA_ScrollPatternNoScroll);
        assert!((unsafe { strip_pat.HorizontalViewSize() }.unwrap() - (300.0 / 900.0 * 100.0)).abs() < 1e-9);
        assert_eq!(unsafe { strip_pat.VerticalViewSize() }.unwrap(), 100.0);

        unsafe { strip_pat.Scroll(ScrollAmount_LargeIncrement, ScrollAmount_NoAmount) }.unwrap();
        assert_eq!(
            unsafe { strip_pat.Scroll(ScrollAmount_SmallIncrement, ScrollAmount_SmallIncrement) },
            Err(invalid_operation())
        );
        unsafe { strip_pat.SetScrollPercent(100.0, UIA_ScrollPatternNoScroll) }.unwrap();

        // Dual-axis board: back-to-back single-axis SetScrollPercent preserves the first axis
        // even before the next tree update; dual Scroll dispatches both axes.
        let board_pat = scroll_pattern(&context, "board");
        assert_eq!(unsafe { board_pat.HorizontallyScrollable() }.unwrap(), BOOL::from(true));
        assert_eq!(unsafe { board_pat.VerticallyScrollable() }.unwrap(), BOOL::from(true));
        assert_eq!(unsafe { board_pat.HorizontalScrollPercent() }.unwrap(), 25.0);
        assert_eq!(unsafe { board_pat.VerticalScrollPercent() }.unwrap(), 25.0);
        assert_eq!(unsafe { board_pat.HorizontalViewSize() }.unwrap(), 50.0);
        assert_eq!(unsafe { board_pat.VerticalViewSize() }.unwrap(), 20.0);
        unsafe { board_pat.Scroll(ScrollAmount_SmallDecrement, ScrollAmount_LargeIncrement) }.unwrap();
        unsafe { board_pat.SetScrollPercent(50.0, UIA_ScrollPatternNoScroll) }.unwrap();
        unsafe { board_pat.SetScrollPercent(UIA_ScrollPatternNoScroll, 50.0) }.unwrap();
        unsafe { board_pat.SetScrollPercent(UIA_ScrollPatternNoScroll, UIA_ScrollPatternNoScroll) }.unwrap();

        // Disabled ScrollView rejects Scroll and SetScrollPercent with UIA_E_ELEMENTNOTENABLED.
        let disabled_pat = scroll_pattern(&context, "disabled");
        assert_eq!(
            unsafe { disabled_pat.Scroll(ScrollAmount_NoAmount, ScrollAmount_LargeIncrement) },
            Err(element_not_enabled())
        );
        assert_eq!(
            unsafe { disabled_pat.SetScrollPercent(UIA_ScrollPatternNoScroll, 50.0) },
            Err(element_not_enabled())
        );

        // Scrollable ListBox exposes ScrollPattern too.
        let list_pat = scroll_pattern(&context, "list");
        assert_eq!(unsafe { list_pat.VerticallyScrollable() }.unwrap(), BOOL::from(true));
        assert_eq!(unsafe { list_pat.VerticalViewSize() }.unwrap(), 25.0);

        let recorded = actions.lock().unwrap().clone();
        assert_eq!(
            recorded,
            vec![
                ActionRequest {
                    action: Action::ScrollDown,
                    target_tree: TreeId::ROOT,
                    target_node: NodeId(1),
                    data: Some(ActionData::ScrollUnit(ScrollUnit::Page)),
                },
                ActionRequest {
                    action: Action::ScrollUp,
                    target_tree: TreeId::ROOT,
                    target_node: NodeId(1),
                    data: Some(ActionData::ScrollUnit(ScrollUnit::Item)),
                },
                ActionRequest {
                    action: Action::SetScrollOffset,
                    target_tree: TreeId::ROOT,
                    target_node: NodeId(1),
                    data: Some(ActionData::SetScrollOffset(Point::new(0.0, 600.0))),
                },
                ActionRequest {
                    action: Action::ScrollRight,
                    target_tree: TreeId::ROOT,
                    target_node: NodeId(2),
                    data: Some(ActionData::ScrollUnit(ScrollUnit::Page)),
                },
                ActionRequest {
                    action: Action::SetScrollOffset,
                    target_tree: TreeId::ROOT,
                    target_node: NodeId(2),
                    data: Some(ActionData::SetScrollOffset(Point::new(600.0, 0.0))),
                },
                ActionRequest {
                    action: Action::ScrollLeft,
                    target_tree: TreeId::ROOT,
                    target_node: NodeId(3),
                    data: Some(ActionData::ScrollUnit(ScrollUnit::Item)),
                },
                ActionRequest {
                    action: Action::ScrollDown,
                    target_tree: TreeId::ROOT,
                    target_node: NodeId(3),
                    data: Some(ActionData::ScrollUnit(ScrollUnit::Page)),
                },
                ActionRequest {
                    action: Action::SetScrollOffset,
                    target_tree: TreeId::ROOT,
                    target_node: NodeId(3),
                    data: Some(ActionData::SetScrollOffset(Point::new(100.0, 100.0))),
                },
                ActionRequest {
                    action: Action::SetScrollOffset,
                    target_tree: TreeId::ROOT,
                    target_node: NodeId(3),
                    data: Some(ActionData::SetScrollOffset(Point::new(100.0, 200.0))),
                },
            ]
        );

        // Disconnected context returns UIA_E_ELEMENTNOTAVAILABLE.
        context.mark_disconnected();
        assert_eq!(unsafe { pane_pat.VerticalScrollPercent() }, Err(element_not_available()));
        assert_eq!(
            unsafe { pane_pat.Scroll(ScrollAmount_NoAmount, ScrollAmount_LargeIncrement) },
            Err(element_not_available())
        );
        assert_eq!(
            unsafe { pane_pat.SetScrollPercent(UIA_ScrollPatternNoScroll, 50.0) },
            Err(element_not_available())
        );
    }

    #[test]
    fn set_scroll_percent_partial_handler_leaves_noscroll_axis_untouched() {
        let mut root = Node::new(Role::Window);
        root.set_children(vec![NodeId(1)]);

        let mut board = Node::new(Role::ScrollView);
        board.set_author_id("board");
        board.set_bounds(Rect::new(0.0, 0.0, 200.0, 100.0));
        board.set_scroll_x(50.0);
        board.set_scroll_x_min(0.0);
        board.set_scroll_x_max(200.0);
        board.set_scroll_y(100.0);
        board.set_scroll_y_min(0.0);
        board.set_scroll_y_max(400.0);
        board.add_action(Action::ScrollUp);
        board.add_action(Action::ScrollDown);
        board.add_action(Action::ScrollLeft);
        board.add_action(Action::ScrollRight);
        board.add_action(Action::SetScrollOffset);

        let (ctx, actions, partials) =
            make_context_with_partial(vec![(NodeId(0), root), (NodeId(1), board)]);
        let pat = scroll_pattern(&ctx, "board");

        unsafe { pat.SetScrollPercent(50.0, UIA_ScrollPatternNoScroll) }.unwrap();
        unsafe { pat.SetScrollPercent(UIA_ScrollPatternNoScroll, 50.0) }.unwrap();
        unsafe { pat.SetScrollPercent(25.0, 75.0) }.unwrap();

        assert_eq!(
            *partials.lock().unwrap(),
            vec![
                PartialScrollOffset {
                    target_tree: TreeId::ROOT,
                    target_node: NodeId(1),
                    x: Some(100.0),
                    y: None,
                },
                PartialScrollOffset {
                    target_tree: TreeId::ROOT,
                    target_node: NodeId(1),
                    x: None,
                    y: Some(200.0),
                },
            ]
        );
        assert_eq!(
            *actions.lock().unwrap(),
            vec![ActionRequest {
                action: Action::SetScrollOffset,
                target_tree: TreeId::ROOT,
                target_node: NodeId(1),
                data: Some(ActionData::SetScrollOffset(Point::new(50.0, 300.0))),
            }]
        );
    }

    #[test]
    fn two_axis_scroll_dispatches_single_atomic_batch_via_batch_handler() {
        let mut root = Node::new(Role::Window);
        root.set_children(vec![NodeId(1)]);

        let mut board = Node::new(Role::ScrollView);
        board.set_author_id("board");
        board.set_bounds(Rect::new(0.0, 0.0, 200.0, 100.0));
        board.set_scroll_x(50.0);
        board.set_scroll_x_min(0.0);
        board.set_scroll_x_max(200.0);
        board.set_scroll_y(100.0);
        board.set_scroll_y_min(0.0);
        board.set_scroll_y_max(400.0);
        board.add_action(Action::ScrollUp);
        board.add_action(Action::ScrollDown);
        board.add_action(Action::ScrollLeft);
        board.add_action(Action::ScrollRight);

        let (ctx, actions, batches) =
            make_context_with_batch(vec![(NodeId(0), root), (NodeId(1), board)]);
        let pat = scroll_pattern(&ctx, "board");

        // Two-axis Scroll delivers both requests in one atomic batch (single host wake).
        unsafe { pat.Scroll(ScrollAmount_SmallDecrement, ScrollAmount_LargeIncrement) }.unwrap();
        // Single-axis Scroll delivers one direct ActionRequest; no-op Scroll delivers nothing.
        unsafe { pat.Scroll(ScrollAmount_NoAmount, ScrollAmount_SmallIncrement) }.unwrap();
        unsafe { pat.Scroll(ScrollAmount_NoAmount, ScrollAmount_NoAmount) }.unwrap();

        assert_eq!(
            *batches.lock().unwrap(),
            vec![vec![
                ActionRequest {
                    action: Action::ScrollLeft,
                    target_tree: TreeId::ROOT,
                    target_node: NodeId(1),
                    data: Some(ActionData::ScrollUnit(ScrollUnit::Item)),
                },
                ActionRequest {
                    action: Action::ScrollDown,
                    target_tree: TreeId::ROOT,
                    target_node: NodeId(1),
                    data: Some(ActionData::ScrollUnit(ScrollUnit::Page)),
                },
            ]]
        );
        assert_eq!(
            *actions.lock().unwrap(),
            vec![ActionRequest {
                action: Action::ScrollDown,
                target_tree: TreeId::ROOT,
                target_node: NodeId(1),
                data: Some(ActionData::ScrollUnit(ScrollUnit::Item)),
            }]
        );
    }

    #[test]
    fn scroll_view_size_avoids_finite_overflow() {
        assert_eq!(scroll_view_size(Some(1e308), 0.0, 1e308), 50.0);
        assert!((scroll_view_size(Some(1e308), -1e308, 1e308) - (100.0 / 3.0)).abs() < 1e-12);
        assert!((scroll_view_size(Some(f64::MAX), -f64::MAX, f64::MAX) - (100.0 / 3.0)).abs() < 1e-12);
        assert_eq!(scroll_view_size(Some(1e308), 0.0, 1.0), 100.0);
        assert_eq!(scroll_view_size(None, 0.0, 100.0), 0.0);
        assert_eq!(scroll_view_size(Some(0.0), 0.0, 100.0), 0.0);
        assert_eq!(scroll_percent(0.0, -1e308, 1e308), 50.0);
        assert_eq!(scroll_percent(0.0, -f64::MAX, f64::MAX), 50.0);
        assert_eq!(offset_for_percent(50.0, -1e308, 1e308), 0.0);
        assert_eq!(offset_for_percent(25.0, -1e308, 1e308), -5e307);

        let mut root = Node::new(Role::Window);
        root.set_children(vec![NodeId(1)]);
        let mut huge = Node::new(Role::ScrollView);
        huge.set_author_id("huge");
        huge.set_bounds(Rect::new(0.0, 0.0, 1e308, 1e308));
        huge.set_scroll_y(0.0);
        huge.set_scroll_y_min(0.0);
        huge.set_scroll_y_max(1e308);
        huge.add_action(Action::ScrollDown);
        let (ctx, _) = make_context(vec![(NodeId(0), root), (NodeId(1), huge)]);
        let pat = scroll_pattern(&ctx, "huge");
        assert_eq!(unsafe { pat.VerticalViewSize() }.unwrap(), 50.0);
    }

    #[test]
    fn scroll_offset_and_bounds_updates_enqueue_uia_property_changes() {
        let make_tree = |y: f64, y_max: f64, x: Option<(f64, f64)>| {
            let mut root = Node::new(Role::Window);
            root.set_children(vec![NodeId(1)]);
            let mut pane = Node::new(Role::ScrollView);
            pane.set_author_id("pane");
            pane.set_bounds(Rect::new(0.0, 0.0, 200.0, 200.0));
            pane.set_scroll_y(y);
            pane.set_scroll_y_min(0.0);
            pane.set_scroll_y_max(y_max);
            pane.add_action(Action::ScrollUp);
            pane.add_action(Action::ScrollDown);
            pane.add_action(Action::ScrollLeft);
            pane.add_action(Action::ScrollRight);
            pane.add_action(Action::SetScrollOffset);
            if let Some((x_pos, x_max)) = x {
                pane.set_scroll_x(x_pos);
                pane.set_scroll_x_min(0.0);
                pane.set_scroll_x_max(x_max);
            }
            Tree::new(
                TreeUpdate {
                    nodes: vec![(NodeId(0), root), (NodeId(1), pane)],
                    tree: Some(TreeInfo::new(NodeId(0))),
                    tree_id: TreeId::ROOT,
                    focus: NodeId(0),
                },
                false,
            )
        };

        fn diff_trees(t0: &Tree, t1: &Tree) -> Vec<QueuedEvent> {
            let (ctx, _) = make_context(vec![(NodeId(0), Node::new(Role::Window))]);
            let element: IRawElementProviderSimple = ctx
                .get_or_create_platform_node(t1.state().root().children().next().unwrap().id())
                .into_interface();
            let old_node = t0.state().root().children().next().unwrap();
            let new_node = t1.state().root().children().next().unwrap();
            let mut old_buf = Vec::new();
            let mut new_buf = Vec::new();
            let mut old_wrap = NodeWrapper {
                node: &old_node,
                string_buffer: &mut old_buf,
            };
            let mut new_wrap = NodeWrapper {
                node: &new_node,
                string_buffer: &mut new_buf,
            };
            let mut queue = Vec::new();
            new_wrap.enqueue_property_changes(&mut queue, &ctx, &element, &mut old_wrap);
            queue
        }
        fn prop(queue: &[QueuedEvent], id: UIA_PROPERTY_ID) -> Option<(&VARIANT, &VARIANT)> {
            queue.iter().find_map(|ev| match ev {
                QueuedEvent::PropertyChanged {
                    property_id,
                    old_value,
                    new_value,
                    ..
                } if *property_id == id => Some((old_value, new_value)),
                _ => None,
            })
        }

        // Transition 1: vertical-only grows to dual-axis scrollable and scrolls.
        let t_vert = make_tree(0.0, 400.0, None);
        let t_dual = make_tree(200.0, 800.0, Some((100.0, 200.0)));
        let queue = diff_trees(&t_vert, &t_dual);

        let (oy, ny) = prop(&queue, UIA_ScrollVerticalScrollPercentPropertyId)
            .expect("VerticalScrollPercent change event");
        assert_eq!(variant_f64(oy), 0.0);
        assert_eq!(variant_f64(ny), 25.0);

        let (ox, nx) = prop(&queue, UIA_ScrollHorizontalScrollPercentPropertyId)
            .expect("HorizontalScrollPercent change event");
        assert_eq!(variant_f64(ox), UIA_ScrollPatternNoScroll);
        assert_eq!(variant_f64(nx), 50.0);

        let (ov, nv) = prop(&queue, UIA_ScrollVerticalViewSizePropertyId)
            .expect("VerticalViewSize change event");
        assert!((variant_f64(ov) - (200.0 / 600.0 * 100.0)).abs() < 1e-9);
        assert_eq!(variant_f64(nv), 20.0);

        let (ohv, nhv) = prop(&queue, UIA_ScrollHorizontalViewSizePropertyId)
            .expect("HorizontalViewSize change event");
        assert_eq!(variant_f64(ohv), 100.0);
        assert_eq!(variant_f64(nhv), 50.0);

        let (ohs, nhs) = prop(&queue, UIA_ScrollHorizontallyScrollablePropertyId)
            .expect("HorizontallyScrollable change event");
        assert!(!variant_bool(ohs));
        assert!(variant_bool(nhs));

        // Transition 2: horizontal-only grows to dual-axis scrollable.
        let t_horiz = make_tree(0.0, 0.0, Some((0.0, 200.0)));
        let queue = diff_trees(&t_horiz, &t_dual);

        let (ovs, nvs) = prop(&queue, UIA_ScrollVerticallyScrollablePropertyId)
            .expect("VerticallyScrollable change event");
        assert!(!variant_bool(ovs));
        assert!(variant_bool(nvs));

        let (oy, ny) = prop(&queue, UIA_ScrollVerticalScrollPercentPropertyId)
            .expect("VerticalScrollPercent change event");
        assert_eq!(variant_f64(oy), UIA_ScrollPatternNoScroll);
        assert_eq!(variant_f64(ny), 25.0);

        let (ov, nv) = prop(&queue, UIA_ScrollVerticalViewSizePropertyId)
            .expect("VerticalViewSize change event");
        assert_eq!(variant_f64(ov), 100.0);
        assert_eq!(variant_f64(nv), 20.0);
    }
}
