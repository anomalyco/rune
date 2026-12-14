// Copyright 2022 The AccessKit Authors. All rights reserved.
// Licensed under the Apache License, Version 2.0 (found in
// the LICENSE-APACHE file) or the MIT license (found in
// the LICENSE-MIT file), at your option.

// Derived from Chromium's accessibility abstraction.
// Copyright 2018 The Chromium Authors. All rights reserved.
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.

#![allow(non_upper_case_globals)]

use accesskit::{
    Action, ActionData, ActionRequest, AriaCurrent, Orientation, Rect, Role, ScrollUnit, TextAlign,
    TextSelection, Toggled,
};
use accesskit_consumer::{FilterResult, FullNodeId, NodeRef, Tree};
use hashbrown::HashMap;
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, ProtocolObject, Sel},
    sel,
};
use objc2_app_kit::*;
use objc2_foundation::{
    NSArray, NSAttributedString, NSAttributedStringKey, NSCopying, NSInteger,
    NSMutableAttributedString, NSMutableDictionary, NSNumber, NSObject, NSPoint, NSRange, NSRect,
    NSString, NSURL, ns_string,
};
use std::{cell::RefCell, rc::{Rc, Weak}};

use crate::{
    context::Context,
    filters::filter,
    long_text::{
        Text, Unit, bounding_boxes, byte_at_point, drawn_state, long_text, spelling_run_at,
        spelling_spans,
    },
    util::*,
};

/// Rune (vendor/accesskit_macos.patch): a table cell's place and span as AppKit's
/// NSAccessibilityCell has them (`AXRowIndexRange`, `AXColumnIndexRange`), from ARIA's row and
/// column index and span: VoiceOver reads a merged cell's rows and columns. A cell without a row
/// index of its own takes its row's, as ARIA's `aria-rowindex` on a row applies to its cells.
fn is_cell_role(role: Role) -> bool {
    matches!(
        role,
        Role::Cell | Role::GridCell | Role::ColumnHeader | Role::RowHeader
    )
}

fn cell_range(node: &NodeRef, row: bool) -> Option<NSRange> {
    if !is_cell_role(node.role()) {
        return None;
    }
    let d = node.data();
    let (index, span) = if row {
        let index = d.row_index().or_else(|| node.filtered_parent(&filter).filter(|p| p.role() == Role::Row).and_then(|p| p.data().row_index()));
        (index, d.row_span())
    } else {
        (d.column_index(), d.column_span())
    };
    index.map(|i| NSRange::new(i, span.unwrap_or(1).max(1)))
}

/// Rune (vendor/accesskit_macos.patch): outline/table row helpers for AppKit's `AXIndex`,
/// `AXDisclosureLevel`, `AXDisclosing`, `AXExpanded`, and `AXVisibleRows`.
fn is_row_role(role: Role) -> bool {
    matches!(role, Role::Row | Role::TreeItem)
}

fn is_table_role(role: Role) -> bool {
    matches!(role, Role::Table | Role::Grid | Role::TreeGrid)
}

fn supports_rows(node: &NodeRef) -> bool {
    NodeWrapper(node).is_container_with_selectable_children() || is_table_role(node.role())
}

fn is_visible_rows_container(node: &NodeRef) -> bool {
    matches!(
        node.role(),
        Role::Tree | Role::Table | Role::Grid | Role::TreeGrid | Role::ListBox
    )
}

fn collect_tree_rows<'a>(node: &NodeRef<'a>, out: &mut Vec<NodeRef<'a>>) {
    for child in node.filtered_children(&filter) {
        match child.role() {
            Role::Tree => {}
            Role::TreeItem => {
                out.push(child);
                collect_tree_rows(&child, out);
            }
            _ => collect_tree_rows(&child, out),
        }
    }
}

fn collect_table_rows<'a>(node: &NodeRef<'a>, out: &mut Vec<NodeRef<'a>>) {
    for child in node.filtered_children(&filter) {
        match child.role() {
            Role::Row => out.push(child),
            Role::Table | Role::Grid | Role::TreeGrid | Role::Tree => {}
            _ => collect_table_rows(&child, out),
        }
    }
}

fn container_rows<'a>(node: &NodeRef<'a>) -> Vec<NodeRef<'a>> {
    let mut rows = Vec::new();
    match node.role() {
        Role::Tree => collect_tree_rows(node, &mut rows),
        Role::Table | Role::Grid | Role::TreeGrid => collect_table_rows(node, &mut rows),
        _ => rows.extend(node.items(filter)),
    }
    rows
}

fn row_container<'a>(node: &NodeRef<'a>) -> Option<NodeRef<'a>> {
    let mut cur = node.filtered_parent(&filter);
    while let Some(parent) = cur {
        match (node.role(), parent.role()) {
            (Role::TreeItem, Role::Tree) => return Some(parent),
            (Role::TreeItem, Role::Table | Role::Grid | Role::TreeGrid) => return None,
            (Role::Row, Role::Table | Role::Grid | Role::TreeGrid) => return Some(parent),
            (Role::Row, Role::Tree) => return None,
            _ => cur = parent.filtered_parent(&filter),
        }
    }
    None
}

fn row_index(node: &NodeRef) -> Option<NSInteger> {
    if !is_row_role(node.role()) {
        return None;
    }
    if let Some(index) = node.data().row_index() {
        return NSInteger::try_from(index).ok();
    }
    let container = row_container(node)?;
    let pos = container_rows(&container)
        .into_iter()
        .position(|row| row.id() == node.id())?;
    NSInteger::try_from(pos).ok()
}

/// AccessKit stores `level` 0-based (matching AppKit's 0-based `AXDisclosureLevel`, where
/// VoiceOver reads 0 as "level 1"). Outline rows without an explicit `level` fall back to
/// their nesting depth among ancestor `TreeItem`s inside the enclosing `Tree`.
fn disclosure_level(node: &NodeRef) -> Option<NSInteger> {
    match node.role() {
        Role::TreeItem => {
            let level = node.level().unwrap_or_else(|| {
                let mut depth = 0usize;
                let mut cur = node.filtered_parent(&filter);
                while let Some(parent) = cur {
                    match parent.role() {
                        Role::TreeItem => depth += 1,
                        Role::Tree => break,
                        _ => {}
                    }
                    cur = parent.filtered_parent(&filter);
                }
                depth
            });
            NSInteger::try_from(level).ok()
        }
        Role::Row => node.level().and_then(|l| NSInteger::try_from(l).ok()),
        _ => None,
    }
}

fn is_disclosing_row(node: &NodeRef) -> bool {
    is_row_role(node.role()) && node.data().is_expanded().is_some()
}

fn supports_disclosing_action(node: &NodeRef) -> bool {
    is_disclosing_row(node)
        && (node.supports_action(Action::Expand, &filter)
            || node.supports_action(Action::Collapse, &filter))
}

fn is_expandable_control(node: &NodeRef) -> bool {
    !is_row_role(node.role()) && node.data().is_expanded().is_some()
}

fn effective_clip_rect(node: &NodeRef) -> Option<Rect> {
    let mut clip: Option<Rect> = None;
    let mut cur = Some(*node);
    while let Some(ancestor) = cur {
        if ancestor.clips_children() {
            if let Some(bbox) = ancestor.bounding_box() {
                clip = Some(match clip {
                    Some(existing) => existing.intersect(bbox),
                    None => bbox,
                });
            }
        }
        cur = ancestor.parent();
    }
    clip
}

fn is_row_visible(row: &NodeRef, clip: Option<Rect>) -> bool {
    if row.is_hidden() {
        return false;
    }
    match (clip, row.bounding_box()) {
        (Some(clip), Some(bbox)) => !bbox.intersect(clip).is_empty(),
        _ => true,
    }
}

/// Rune (vendor/accesskit_macos.patch): table and grid header resolution for AppKit's
/// `AXColumnHeaderUIElements`, `AXRowHeaderUIElements`, and `AXHeader`.
fn ranges_overlap(a: (usize, usize), b: (usize, usize)) -> bool {
    a.1 > 0
        && b.1 > 0
        && a.0 <= b.0.saturating_add(b.1 - 1)
        && b.0 <= a.0.saturating_add(a.1 - 1)
}

fn enclosing_table<'a>(node: &NodeRef<'a>) -> Option<NodeRef<'a>> {
    let mut cur = node.filtered_parent(&filter);
    while let Some(parent) = cur {
        if is_table_role(parent.role()) {
            return Some(parent);
        }
        if parent.role() == Role::Tree {
            return None;
        }
        cur = parent.filtered_parent(&filter);
    }
    None
}

fn collect_row_cells<'a>(node: &NodeRef<'a>, out: &mut Vec<NodeRef<'a>>) {
    for child in node.filtered_children(&filter) {
        if is_cell_role(child.role()) {
            out.push(child);
        } else if !is_table_role(child.role())
            && !is_row_role(child.role())
            && child.role() != Role::Tree
        {
            collect_row_cells(&child, out);
        }
    }
}

struct ResolvedTableCell<'a> {
    node: NodeRef<'a>,
    row: (usize, usize),
    col: (usize, usize),
}

fn resolve_table_cells<'a>(table: &NodeRef<'a>) -> Vec<ResolvedTableCell<'a>> {
    let mut resolved = Vec::new();
    let mut occupied: Vec<((usize, usize), (usize, usize))> = Vec::new();
    for (row_pos, row_node) in container_rows(table).into_iter().enumerate() {
        let row_base = row_node.data().row_index().unwrap_or(row_pos);
        let mut row_cells = Vec::new();
        collect_row_cells(&row_node, &mut row_cells);
        let mut next_col = 0usize;
        for cell in row_cells {
            let r_start = cell.data().row_index().unwrap_or(row_base);
            let r_span = cell.data().row_span().unwrap_or(1).max(1);
            let c_span = cell.data().column_span().unwrap_or(1).max(1);
            let c_start = match cell.data().column_index() {
                Some(c) => c,
                None => {
                    while occupied.iter().any(|&(occ_r, occ_c)| {
                        ranges_overlap((r_start, r_span), occ_r)
                            && ranges_overlap((next_col, c_span), occ_c)
                    }) {
                        let Some(next) = next_col.checked_add(1) else {
                            break;
                        };
                        next_col = next;
                    }
                    next_col
                }
            };
            next_col = c_start.saturating_add(c_span);
            let row = (r_start, r_span);
            let col = (c_start, c_span);
            if r_span > 1 {
                occupied.push((row, col));
            }
            resolved.push(ResolvedTableCell {
                node: cell,
                row,
                col,
            });
        }
    }
    resolved
}

fn supports_table_headers(node: &NodeRef) -> bool {
    is_table_role(node.role()) || (is_cell_role(node.role()) && enclosing_table(node).is_some())
}

fn table_headers_for_node<'a>(
    node: &NodeRef<'a>,
    header_role: Role,
) -> Option<Vec<NodeRef<'a>>> {
    if is_table_role(node.role()) {
        return Some(
            resolve_table_cells(node)
                .into_iter()
                .filter(|c| c.node.role() == header_role)
                .map(|c| c.node)
                .collect(),
        );
    }
    if !is_cell_role(node.role()) {
        return None;
    }
    let table = enclosing_table(node)?;
    let cells = resolve_table_cells(&table);
    let Some(target) = cells.iter().find(|c| c.node.id() == node.id()) else {
        return Some(Vec::new());
    };
    let target_row = target.row;
    let target_col = target.col;
    let target_role = node.role();
    let target_id = node.id();
    Some(
        cells
            .into_iter()
            .filter(|c| {
                if c.node.role() != header_role || c.node.id() == target_id {
                    return false;
                }
                match header_role {
                    Role::ColumnHeader => {
                        ranges_overlap(c.col, target_col)
                            && (target_role != Role::ColumnHeader || c.row.0 < target_row.0)
                    }
                    Role::RowHeader => {
                        ranges_overlap(c.row, target_row)
                            && (target_role != Role::RowHeader || c.col.0 < target_col.0)
                    }
                    _ => false,
                }
            })
            .map(|c| c.node)
            .collect(),
    )
}

fn row_has_column_header(row: &NodeRef<'_>) -> bool {
    let mut cells = Vec::new();
    collect_row_cells(row, &mut cells);
    cells.iter().any(|cell| cell.role() == Role::ColumnHeader)
}

fn find_header_row_group<'a>(node: &NodeRef<'a>) -> Option<NodeRef<'a>> {
    for child in node.filtered_children(&filter) {
        match child.role() {
            Role::RowGroup => {
                let mut rows = Vec::new();
                collect_table_rows(&child, &mut rows);
                if !rows.is_empty() && rows.iter().all(row_has_column_header) {
                    return Some(child);
                }
            }
            Role::Row | Role::Table | Role::Grid | Role::TreeGrid | Role::Tree => {}
            _ => {
                if let Some(found) = find_header_row_group(&child) {
                    return Some(found);
                }
            }
        }
    }
    None
}

fn table_header<'a>(node: &NodeRef<'a>) -> Option<NodeRef<'a>> {
    if !is_table_role(node.role()) {
        return None;
    }
    find_header_row_group(node)
        .or_else(|| container_rows(node).into_iter().find(row_has_column_header))
}

/// Rune (vendor/accesskit_macos.patch): build one `NSAttributedString` slice carrying the text
/// attributes of `node` plus `AXMarkedMisspelled`/`AXMisspelled` when `is_spelling_error` is set.
fn attributed_text_part(
    node: &NodeRef,
    text: &str,
    is_spelling_error: bool,
) -> Retained<NSAttributedString> {
    let ns_text = NSString::from_str(text);
    let attrs = NSMutableDictionary::<NSAttributedStringKey, AnyObject>::new();
    if let Some(color) = node.background_color() {
        attrs.insert(
            unsafe { NSAccessibilityBackgroundColorTextAttribute },
            &*to_color_attribute(color),
        );
    }
    if let Some(color) = node.foreground_color() {
        attrs.insert(
            unsafe { NSAccessibilityForegroundColorTextAttribute },
            &*to_color_attribute(color),
        );
    }
    let font_attrs = NSMutableDictionary::<NSAccessibilityFontAttributeKey, AnyObject>::new();
    if let Some(family) = node.font_family() {
        font_attrs.insert(
            unsafe { NSAccessibilityFontFamilyKey },
            &*NSString::from_str(family),
        );
    }
    if let Some(size) = node.font_size() {
        font_attrs.insert(
            unsafe { NSAccessibilityFontSizeKey },
            &*NSNumber::new_f32(size),
        );
    }
    if let Some(weight) = node.font_weight() {
        if weight >= 700.0 {
            font_attrs.insert(ns_string!("AXFontBold"), &*NSNumber::new_bool(true));
        }
    }
    if node.is_italic() {
        font_attrs.insert(ns_string!("AXFontItalic"), &*NSNumber::new_bool(true));
    }
    if !font_attrs.is_empty() {
        attrs.insert(unsafe { NSAccessibilityFontTextAttribute }, &*font_attrs);
    }
    if let Some(deco) = node.underline() {
        attrs.insert(
            unsafe { NSAccessibilityUnderlineTextAttribute },
            &*NSNumber::new_bool(true),
        );
        attrs.insert(
            unsafe { NSAccessibilityUnderlineColorTextAttribute },
            &*to_color_attribute(deco.color),
        );
    }
    if let Some(deco) = node.strikethrough() {
        attrs.insert(
            unsafe { NSAccessibilityStrikethroughTextAttribute },
            &*NSNumber::new_bool(true),
        );
        attrs.insert(
            unsafe { NSAccessibilityStrikethroughColorTextAttribute },
            &*to_color_attribute(deco.color),
        );
    }
    if is_spelling_error {
        attrs.insert(
            unsafe { NSAccessibilityMarkedMisspelledTextAttribute },
            &*NSNumber::new_bool(true),
        );
        attrs.insert(
            unsafe { NSAccessibilityMisspelledTextAttribute },
            &*NSNumber::new_bool(true),
        );
    }
    if let Some(language) = node.language() {
        attrs.insert(
            unsafe { NSAccessibilityLanguageTextAttribute },
            &*NSString::from_str(language),
        );
    }
    if let Some(align) = node.text_align() {
        let ns_align = match align {
            TextAlign::Left => NSTextAlignment::Left,
            TextAlign::Center => NSTextAlignment::Center,
            TextAlign::Right => NSTextAlignment::Right,
            TextAlign::Justify => NSTextAlignment::Justified,
        };
        attrs.insert(
            unsafe { NSAccessibilityTextAlignmentAttribute },
            &*NSNumber::new_isize(ns_align.0),
        );
    }
    unsafe { NSAttributedString::new_with_attributes(&ns_text, &attrs) }
}

/// Rune: bytes `a..b` of a long field's value ([`long_text`]) as AppKit's range.
fn long_ns_range(text: Text, a: usize, b: usize, key: u64) -> NSRange {
    let (start, len) = text.utf16_span_with(a, b, key);
    NSRange::new(start, len)
}

/// Rune: AppKit's range in a long field's value as bytes.
fn long_bytes(text: Text, range: NSRange, key: u64) -> (usize, usize) {
    (
        text.from_utf16_with(range.location, key),
        text.from_utf16_with(range.location.saturating_add(range.length), key),
    )
}

/// Rune: the character at `index` (UTF-16) in a long field's value.
fn long_char(text: Text, index: usize, key: u64) -> NSRange {
    let at = text.from_utf16_with(index, key);
    long_ns_range(text, at, text.next(at, Unit::Character), key)
}

const SCROLL_TO_VISIBLE_ACTION: &str = "AXScrollToVisible";
// Rune (vendor/accesskit_macos.patch): AppKit scroll-area page actions used by VoiceOver
// (VO-Page Up/Down and VO-Shift-Page Up/Down on AXScrollArea).
const SCROLL_UP_BY_PAGE_ACTION: &str = "AXScrollUpByPage";
const SCROLL_DOWN_BY_PAGE_ACTION: &str = "AXScrollDownByPage";
const SCROLL_LEFT_BY_PAGE_ACTION: &str = "AXScrollLeftByPage";
const SCROLL_RIGHT_BY_PAGE_ACTION: &str = "AXScrollRightByPage";

fn scroll_page_actions() -> [(&'static NSString, Action); 4] {
    [
        (ns_string!(SCROLL_UP_BY_PAGE_ACTION), Action::ScrollUp),
        (ns_string!(SCROLL_DOWN_BY_PAGE_ACTION), Action::ScrollDown),
        (ns_string!(SCROLL_LEFT_BY_PAGE_ACTION), Action::ScrollLeft),
        (ns_string!(SCROLL_RIGHT_BY_PAGE_ACTION), Action::ScrollRight),
    ]
}

fn axis_can_scroll(min: Option<f64>, max: Option<f64>) -> bool {
    min.is_none_or(f64::is_finite)
        && max.is_none_or(f64::is_finite)
        && match (min, max) {
            (Some(min), Some(max)) => max > min,
            _ => true,
        }
}

fn supports_scroll_page_action(node: &NodeRef, action: Action) -> bool {
    if node.is_disabled() || !node.supports_action(action, &filter) {
        return false;
    }
    match action {
        Action::ScrollUp | Action::ScrollDown => {
            axis_can_scroll(node.scroll_y_min(), node.scroll_y_max())
        }
        Action::ScrollLeft | Action::ScrollRight => {
            axis_can_scroll(node.scroll_x_min(), node.scroll_x_max())
        }
        _ => false,
    }
}

// Rune (vendor/accesskit_macos.patch): WebKit/Chromium `AXARIACurrent` token for VoiceOver.
fn aria_current_str(node: &NodeRef) -> Option<&'static str> {
    match node.aria_current()? {
        AriaCurrent::False => None,
        AriaCurrent::True => Some("true"),
        AriaCurrent::Page => Some("page"),
        AriaCurrent::Step => Some("step"),
        AriaCurrent::Location => Some("location"),
        AriaCurrent::Date => Some("date"),
        AriaCurrent::Time => Some("time"),
    }
}

// Rune (vendor/accesskit_macos.patch): default `AXRoleDescription` when AppKit's
// role/subrole pair does not distinguish the ARIA role (for example `Role::Feed`,
// which shares `AXGroup` + `AXApplicationGroup` with `Role::Group`).
fn default_role_description(role: Role) -> Option<&'static str> {
    match role {
        Role::Feed => Some("feed"),
        _ => None,
    }
}

fn ns_role(node: &NodeRef) -> &'static NSAccessibilityRole {
    let role = node.role();
    // TODO: Handle special cases.
    unsafe {
        match role {
            Role::Unknown => NSAccessibilityUnknownRole,
            Role::TextRun => NSAccessibilityUnknownRole,
            Role::Cell | Role::GridCell => NSAccessibilityCellRole,
            Role::Label => NSAccessibilityStaticTextRole,
            Role::Image => NSAccessibilityImageRole,
            Role::Link => NSAccessibilityLinkRole,
            Role::Row => NSAccessibilityRowRole,
            Role::ListItem => NSAccessibilityGroupRole,
            Role::ListMarker => ns_string!("AXListMarker"),
            Role::TreeItem => NSAccessibilityRowRole,
            Role::ListBoxOption => NSAccessibilityStaticTextRole,
            Role::MenuItem => NSAccessibilityMenuItemRole,
            Role::MenuListOption => NSAccessibilityMenuItemRole,
            Role::Paragraph => NSAccessibilityGroupRole,
            Role::GenericContainer => NSAccessibilityUnknownRole,
            Role::CheckBox => NSAccessibilityCheckBoxRole,
            Role::RadioButton => NSAccessibilityRadioButtonRole,
            Role::TextInput
            | Role::SearchInput
            | Role::EmailInput
            | Role::NumberInput
            | Role::PasswordInput
            | Role::PhoneNumberInput
            | Role::UrlInput => NSAccessibilityTextFieldRole,
            Role::Button => {
                if node.toggled().is_some() {
                    NSAccessibilityCheckBoxRole
                } else {
                    NSAccessibilityButtonRole
                }
            }
            Role::DefaultButton => NSAccessibilityButtonRole,
            Role::Pane => NSAccessibilityUnknownRole,
            Role::RowHeader => NSAccessibilityCellRole,
            Role::ColumnHeader => NSAccessibilityCellRole,
            Role::RowGroup => NSAccessibilityGroupRole,
            Role::List => NSAccessibilityListRole,
            Role::Table => NSAccessibilityTableRole,
            Role::LayoutTableCell => NSAccessibilityGroupRole,
            Role::LayoutTableRow => NSAccessibilityGroupRole,
            Role::LayoutTable => NSAccessibilityGroupRole,
            Role::Switch => NSAccessibilityCheckBoxRole,
            Role::Menu => NSAccessibilityMenuRole,
            Role::MultilineTextInput => NSAccessibilityTextAreaRole,
            Role::DateInput | Role::DateTimeInput | Role::WeekInput | Role::MonthInput => {
                ns_string!("AXDateField")
            }
            Role::TimeInput => ns_string!("AXTimeField"),
            Role::Abbr => NSAccessibilityGroupRole,
            Role::Alert => NSAccessibilityGroupRole,
            Role::AlertDialog => NSAccessibilityWindowRole,
            Role::Application => NSAccessibilityGroupRole,
            Role::Article => NSAccessibilityGroupRole,
            Role::Audio => NSAccessibilityGroupRole,
            Role::Banner => NSAccessibilityGroupRole,
            Role::Blockquote => NSAccessibilityGroupRole,
            Role::Canvas => NSAccessibilityImageRole,
            Role::Caption => NSAccessibilityGroupRole,
            Role::Caret => NSAccessibilityUnknownRole,
            Role::Code => NSAccessibilityGroupRole,
            Role::ColorWell => NSAccessibilityColorWellRole,
            Role::ComboBox => NSAccessibilityPopUpButtonRole,
            Role::EditableComboBox => NSAccessibilityComboBoxRole,
            Role::Complementary => NSAccessibilityGroupRole,
            Role::Comment => NSAccessibilityGroupRole,
            Role::ContentDeletion => NSAccessibilityGroupRole,
            Role::ContentInsertion => NSAccessibilityGroupRole,
            Role::ContentInfo => NSAccessibilityGroupRole,
            Role::Definition => NSAccessibilityGroupRole,
            Role::DescriptionList => NSAccessibilityListRole,
            Role::Details => NSAccessibilityGroupRole,
            Role::Dialog => NSAccessibilityWindowRole,
            Role::DisclosureTriangle => NSAccessibilityButtonRole,
            Role::Document => NSAccessibilityGroupRole,
            Role::EmbeddedObject => NSAccessibilityGroupRole,
            Role::Emphasis => NSAccessibilityGroupRole,
            // Rune (vendor/accesskit_macos.patch): AppKit's group role (`AXGroup`, with
            // subrole `AXApplicationGroup` and default role description `"feed"`), matching
            // W3C Core-AAM instead of `AXUnknown` so VoiceOver can name, enter, and count
            // articles.
            Role::Feed => NSAccessibilityGroupRole,
            Role::FigureCaption => NSAccessibilityGroupRole,
            Role::Figure => NSAccessibilityGroupRole,
            Role::Footer => NSAccessibilityGroupRole,
            Role::Form => NSAccessibilityGroupRole,
            Role::Grid => NSAccessibilityTableRole,
            Role::Group => NSAccessibilityGroupRole,
            Role::Header => NSAccessibilityGroupRole,
            // Rune (vendor/accesskit_macos.patch): AppKit's heading role, which VoiceOver's
            // rotor and VO-Command-H find, as WebKit and Chromium give it. The published
            // "Heading" is no role VoiceOver knows.
            Role::Heading => ns_string!("AXHeading"),
            Role::Iframe => NSAccessibilityGroupRole,
            Role::IframePresentational => NSAccessibilityGroupRole,
            Role::ImeCandidate => NSAccessibilityUnknownRole,
            Role::Keyboard => NSAccessibilityUnknownRole,
            Role::Legend => NSAccessibilityGroupRole,
            Role::LineBreak => NSAccessibilityGroupRole,
            Role::ListBox => NSAccessibilityListRole,
            Role::Log => NSAccessibilityGroupRole,
            Role::Main => NSAccessibilityGroupRole,
            Role::Mark => NSAccessibilityGroupRole,
            Role::Marquee => NSAccessibilityGroupRole,
            Role::Math => NSAccessibilityGroupRole,
            Role::MenuBar => NSAccessibilityMenuBarRole,
            Role::MenuItemCheckBox => NSAccessibilityMenuItemRole,
            Role::MenuItemRadio => NSAccessibilityMenuItemRole,
            Role::MenuListPopup => NSAccessibilityMenuRole,
            Role::Meter => NSAccessibilityLevelIndicatorRole,
            Role::Navigation => NSAccessibilityGroupRole,
            Role::Note => NSAccessibilityGroupRole,
            Role::PluginObject => NSAccessibilityGroupRole,
            Role::ProgressIndicator => NSAccessibilityProgressIndicatorRole,
            Role::RadioGroup => NSAccessibilityRadioGroupRole,
            Role::Region => NSAccessibilityGroupRole,
            Role::RootWebArea => ns_string!("AXWebArea"),
            Role::Ruby => NSAccessibilityGroupRole,
            Role::RubyAnnotation => NSAccessibilityUnknownRole,
            Role::ScrollBar => NSAccessibilityScrollBarRole,
            // Rune (vendor/accesskit_macos.patch): AppKit's scroll area role (`AXScrollArea`),
            // as WebKit and Chromium expose scrolling containers so VoiceOver announces
            // "scroll area" instead of "unknown".
            Role::ScrollView => NSAccessibilityScrollAreaRole,
            Role::Search => NSAccessibilityGroupRole,
            Role::Section => NSAccessibilityGroupRole,
            Role::SectionFooter => NSAccessibilityGroupRole,
            Role::SectionHeader => NSAccessibilityGroupRole,
            Role::Slider => NSAccessibilitySliderRole,
            Role::SpinButton => NSAccessibilityIncrementorRole,
            Role::Splitter => NSAccessibilitySplitterRole,
            Role::Status => NSAccessibilityGroupRole,
            Role::Strong => NSAccessibilityGroupRole,
            Role::Suggestion => NSAccessibilityGroupRole,
            Role::SvgRoot => NSAccessibilityGroupRole,
            Role::Tab => NSAccessibilityRadioButtonRole,
            Role::TabList => NSAccessibilityTabGroupRole,
            Role::TabPanel => NSAccessibilityGroupRole,
            Role::Term => NSAccessibilityGroupRole,
            Role::Time => NSAccessibilityGroupRole,
            Role::Timer => NSAccessibilityGroupRole,
            Role::TitleBar => NSAccessibilityStaticTextRole,
            Role::Toolbar => NSAccessibilityToolbarRole,
            Role::Tooltip => NSAccessibilityGroupRole,
            Role::Tree => NSAccessibilityOutlineRole,
            Role::TreeGrid => NSAccessibilityTableRole,
            Role::Video => NSAccessibilityGroupRole,
            Role::WebView => NSAccessibilityUnknownRole,
            // Use the group role for Role::Window, since the NSWindow
            // provides the top-level accessibility object for the window.
            Role::Window => NSAccessibilityGroupRole,
            Role::PdfActionableHighlight => NSAccessibilityButtonRole,
            Role::PdfRoot => NSAccessibilityGroupRole,
            Role::GraphicsDocument => NSAccessibilityGroupRole,
            Role::GraphicsObject => NSAccessibilityGroupRole,
            Role::GraphicsSymbol => NSAccessibilityImageRole,
            Role::DocAbstract => NSAccessibilityGroupRole,
            Role::DocAcknowledgements => NSAccessibilityGroupRole,
            Role::DocAfterword => NSAccessibilityGroupRole,
            Role::DocAppendix => NSAccessibilityGroupRole,
            Role::DocBackLink => NSAccessibilityLinkRole,
            Role::DocBiblioEntry => NSAccessibilityGroupRole,
            Role::DocBibliography => NSAccessibilityGroupRole,
            Role::DocBiblioRef => NSAccessibilityGroupRole,
            Role::DocChapter => NSAccessibilityGroupRole,
            Role::DocColophon => NSAccessibilityGroupRole,
            Role::DocConclusion => NSAccessibilityGroupRole,
            Role::DocCover => NSAccessibilityImageRole,
            Role::DocCredit => NSAccessibilityGroupRole,
            Role::DocCredits => NSAccessibilityGroupRole,
            Role::DocDedication => NSAccessibilityGroupRole,
            Role::DocEndnote => NSAccessibilityGroupRole,
            Role::DocEndnotes => NSAccessibilityGroupRole,
            Role::DocEpigraph => NSAccessibilityGroupRole,
            Role::DocEpilogue => NSAccessibilityGroupRole,
            Role::DocErrata => NSAccessibilityGroupRole,
            Role::DocExample => NSAccessibilityGroupRole,
            Role::DocFootnote => NSAccessibilityGroupRole,
            Role::DocForeword => NSAccessibilityGroupRole,
            Role::DocGlossary => NSAccessibilityGroupRole,
            Role::DocGlossRef => NSAccessibilityLinkRole,
            Role::DocIndex => NSAccessibilityGroupRole,
            Role::DocIntroduction => NSAccessibilityGroupRole,
            Role::DocNoteRef => NSAccessibilityLinkRole,
            Role::DocNotice => NSAccessibilityGroupRole,
            Role::DocPageBreak => NSAccessibilitySplitterRole,
            Role::DocPageFooter => NSAccessibilityGroupRole,
            Role::DocPageHeader => NSAccessibilityGroupRole,
            Role::DocPageList => NSAccessibilityGroupRole,
            Role::DocPart => NSAccessibilityGroupRole,
            Role::DocPreface => NSAccessibilityGroupRole,
            Role::DocPrologue => NSAccessibilityGroupRole,
            Role::DocPullquote => NSAccessibilityGroupRole,
            Role::DocQna => NSAccessibilityGroupRole,
            Role::DocSubtitle => ns_string!("AXHeading"),
            Role::DocTip => NSAccessibilityGroupRole,
            Role::DocToc => NSAccessibilityGroupRole,
            Role::ListGrid => NSAccessibilityUnknownRole,
            Role::Terminal => NSAccessibilityTextAreaRole,
        }
    }
}

fn label_is_exposed_in_value(role: Role) -> bool {
    matches!(
        role,
        Role::Label
            | Role::ListBoxOption
            | Role::ListMarker
            | Role::MenuListOption
            | Role::TitleBar
    )
}

fn ns_sub_role(node: &NodeRef) -> Option<&'static NSAccessibilitySubrole> {
    let role = node.role();

    unsafe {
        match role {
            Role::Alert => Some(ns_string!("AXApplicationAlert")),
            Role::AlertDialog => Some(NSAccessibilityDialogSubrole),
            Role::Application => Some(ns_string!("AXWebApplication")),
            Role::Article => Some(ns_string!("AXDocumentArticle")),
            Role::Banner => Some(ns_string!("AXLandmarkBanner")),
            Role::Button if node.toggled().is_some() => Some(NSAccessibilityToggleSubrole),
            Role::Code => Some(ns_string!("AXCodeStyleGroup")),
            Role::Complementary => Some(ns_string!("AXLandmarkComplementary")),
            Role::ContentDeletion => Some(ns_string!("AXDeleteStyleGroup")),
            Role::ContentInsertion => Some(ns_string!("AXInsertStyleGroup")),
            Role::ContentInfo => Some(ns_string!("AXLandmarkContentInfo")),
            Role::Definition => Some(ns_string!("AXDefinition")),
            Role::Dialog => Some(NSAccessibilityDialogSubrole),
            Role::Document => Some(ns_string!("AXDocument")),
            Role::Emphasis => Some(ns_string!("AXEmphasisStyleGroup")),
            Role::Feed => Some(ns_string!("AXApplicationGroup")),
            Role::Footer => Some(ns_string!("AXLandmarkContentInfo")),
            Role::Form => Some(ns_string!("AXLandmarkForm")),
            Role::GraphicsDocument => Some(ns_string!("AXDocument")),
            Role::Group => Some(ns_string!("AXApplicationGroup")),
            Role::Header => Some(ns_string!("AXLandmarkBanner")),
            Role::Log => Some(ns_string!("AXApplicationLog")),
            Role::Main => Some(ns_string!("AXLandmarkMain")),
            Role::Marquee => Some(ns_string!("AXApplicationMarquee")),
            Role::Math => Some(ns_string!("AXDocumentMath")),
            Role::Meter => Some(ns_string!("AXMeter")),
            Role::Navigation => Some(ns_string!("AXLandmarkNavigation")),
            Role::Note => Some(ns_string!("AXDocumentNote")),
            Role::PasswordInput => Some(NSAccessibilitySecureTextFieldSubrole),
            Role::Region => Some(ns_string!("AXLandmarkRegion")),
            Role::Search => Some(ns_string!("AXLandmarkSearch")),
            Role::SearchInput => Some(NSAccessibilitySearchFieldSubrole),
            Role::SectionFooter => Some(ns_string!("AXSectionFooter")),
            Role::SectionHeader => Some(ns_string!("AXSectionHeader")),
            Role::Status => Some(ns_string!("AXApplicationStatus")),
            Role::Strong => Some(ns_string!("AXStrongStyleGroup")),
            Role::Switch => Some(NSAccessibilitySwitchSubrole),
            Role::Tab => Some(NSAccessibilityTabButtonSubrole),
            Role::TabPanel => Some(ns_string!("AXTabPanel")),
            Role::Term => Some(ns_string!("AXTerm")),
            Role::Time => Some(ns_string!("AXTimeGroup")),
            Role::Timer => Some(ns_string!("AXApplicationTimer")),
            Role::TreeItem => Some(NSAccessibilityOutlineRowSubrole),
            Role::Tooltip => Some(ns_string!("AXUserInterfaceTooltip")),
            _ => None,
        }
    }
}

pub(crate) fn can_be_focused(node: &NodeRef) -> bool {
    filter(node) == FilterResult::Include && node.role() != Role::Window
}

#[derive(PartialEq)]
pub(crate) enum Value {
    Bool(bool),
    Number(f64),
    String(String),
}

pub(crate) struct NodeWrapper<'a>(pub(crate) &'a NodeRef<'a>);

impl NodeWrapper<'_> {
    fn is_root(&self) -> bool {
        self.0.is_root()
    }

    pub(crate) fn title(&self) -> Option<String> {
        if self.is_root() && self.0.role() == Role::Window {
            // If the group element that we expose for the top-level window
            // includes a title, VoiceOver behavior is broken.
            return None;
        }
        if label_is_exposed_in_value(self.0.role()) {
            return None;
        }
        self.0.label()
    }

    pub(crate) fn label(&self) -> Option<String> {
        if self.0.label_comes_from_value() {
            self.0.value()
        } else {
            self.0.label()
        }
    }

    pub(crate) fn description(&self) -> Option<String> {
        self.0.description()
    }

    pub(crate) fn placeholder(&self) -> Option<&str> {
        self.0.placeholder()
    }

    pub(crate) fn value(&self) -> Option<Value> {
        if let Some(toggled) = self.0.toggled() {
            return Some(Value::Bool(toggled != Toggled::False));
        }
        if self.0.role() == Role::Tab {
            // On Mac, tabs are exposed as radio buttons, and are treated as checkable.
            // Also, `Node::is_selected` is mapped to checked via `accessibilityValue`.
            return Some(Value::Bool(self.0.is_selected().unwrap_or(false)));
        }
        if label_is_exposed_in_value(self.0.role()) {
            if let Some(label) = self.0.label() {
                return Some(Value::String(label));
            }
        }
        // Rune (vendor/accesskit_macos.patch): a heading's value is its level, as WebKit and
        // Chromium give VoiceOver ("heading level 2"); Rune sets AccessKit's level one less
        // (`a11y/node.rs`), and ARIA's default is 2.
        if self.0.role() == Role::Heading {
            return Some(Value::Number(self.0.level().map_or(2, |l| l + 1).clamp(1, 9) as f64));
        }
        if let Some(value) = self.0.value() {
            return Some(Value::String(value));
        }
        if let Some(value) = self.0.numeric_value() {
            return Some(Value::Number(value));
        }
        None
    }

    pub(crate) fn supports_text_ranges(&self) -> bool {
        self.0.supports_text_ranges()
    }

    pub(crate) fn raw_text_selection(&self) -> Option<&TextSelection> {
        self.0.raw_text_selection()
    }

    fn is_container_with_selectable_children(&self) -> bool {
        self.0.is_container_with_selectable_children() && self.0.role() != Role::TabList
    }

    pub(crate) fn is_item_like(&self) -> bool {
        self.0.is_item_like() && self.0.role() != Role::Tab
    }
}

// Rune (vendor/accesskit_macos.patch): target object for `NSAccessibilityCustomAction`
// (which holds its target weakly, so `PlatformNodeIvars::custom_action_targets` retains it).
struct CustomActionTargetIvars {
    context: Weak<Context>,
    node_id: FullNodeId,
    action_id: i32,
    #[cfg(test)]
    owner_thread: std::thread::ThreadId,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "AccessKitCustomActionTarget"]
    #[ivars = CustomActionTargetIvars]
    struct CustomActionTarget;

    impl CustomActionTarget {
        #[unsafe(method(performCustomAction))]
        fn perform_custom_action(&self) -> bool {
            // Rune (vendor/accesskit_macos.patch): never touch non-Send Rc/Weak/RefCell ivars
            // if AppKit dispatches this Objective-C selector off the main thread.
            if !self.on_main_thread() {
                false
            } else {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let ivars = self.ivars();
                    let Some(context) = ivars.context.upgrade() else {
                        return false;
                    };
                    // Rune (vendor/accesskit_macos.patch): record external custom-action activity.
                    crate::subclass::note_ax_query(&context.last_ax_query_ms);
                    let tree = context.tree.borrow();
                    let state = tree.state();
                    let Some(node) = state.node_by_id(ivars.node_id) else {
                        return false;
                    };
                    if !node.supports_action(Action::CustomAction, &filter) {
                        return false;
                    }
                    let Some((target_node, target_tree)) = state.locate_node(node.id()) else {
                        return false;
                    };
                    drop(tree);
                    context.do_action(ActionRequest {
                        action: Action::CustomAction,
                        target_tree,
                        target_node,
                        data: Some(ActionData::CustomAction(ivars.action_id)),
                    });
                    true
                }))
                .unwrap_or(false)
            }
        }
    }
);

impl CustomActionTarget {
    fn new(context: Weak<Context>, node_id: FullNodeId, action_id: i32) -> Retained<Self> {
        let this = Self::alloc().set_ivars(CustomActionTargetIvars {
            context,
            node_id,
            action_id,
            #[cfg(test)]
            owner_thread: std::thread::current().id(),
        });
        unsafe { msg_send![super(this), init] }
    }

    #[inline]
    fn on_main_thread(&self) -> bool {
        #[cfg(not(test))]
        {
            MainThreadMarker::new().is_some()
        }
        #[cfg(test)]
        {
            MainThreadMarker::new().is_some()
                || std::thread::current().id() == self.ivars().owner_thread
        }
    }
}

#[derive(Debug)]
pub(crate) struct PlatformNodeIvars {
    context: Weak<Context>,
    node_id: FullNodeId,
    custom_action_targets: RefCell<HashMap<i32, Retained<NSObject>>>,
    #[cfg(test)]
    owner_thread: std::thread::ThreadId,
}

define_class!(
    #[unsafe(super(NSAccessibilityElement, NSObject))]
    #[name = "AccessKitNode"]
    #[ivars = PlatformNodeIvars]
    #[derive(Debug)]
    pub(crate) struct PlatformNode;

    impl PlatformNode {
        #[unsafe(method_id(accessibilityParent))]
        fn parent(&self) -> Option<Retained<AnyObject>> {
            self.resolve_with_context(|node, _, context| {
                if let Some(parent) = node.filtered_parent(&filter) {
                    Some(Retained::into_super(Retained::into_super(Retained::into_super(
                        context.get_or_create_platform_node(parent.id()),
                    ))))
                } else {
                    context
                        .view
                        .load()
                        .and_then(|view| NSAccessibility::accessibilityParent(&*view))
                }
            })
            .flatten()
        }

        #[unsafe(method_id(accessibilityWindow))]
        fn window(&self) -> Option<Retained<AnyObject>> {
            self.resolve_with_context(|_, _, context| {
                context
                    .view
                    .load()
                    .and_then(|view| NSAccessibility::accessibilityParent(&*view))
            })
            .flatten()
        }

        #[unsafe(method_id(accessibilityTopLevelUIElement))]
        fn top_level(&self) -> Option<Retained<AnyObject>> {
            self.resolve_with_context(|_, _, context| {
                context
                    .view
                    .load()
                    .and_then(|view| NSAccessibility::accessibilityParent(&*view))
            })
            .flatten()
        }

        #[unsafe(method_id(accessibilityChildren))]
        fn children(&self) -> Option<Retained<NSArray<PlatformNode>>> {
            self.children_internal()
        }

        #[unsafe(method_id(accessibilityChildrenInNavigationOrder))]
        fn children_in_navigation_order(&self) -> Option<Retained<NSArray<PlatformNode>>> {
            // For now, we assume the children are in navigation order.
            self.children_internal()
        }

        #[unsafe(method_id(accessibilitySelectedChildren))]
        fn selected_children(&self) -> Option<Retained<NSArray<PlatformNode>>> {
            self.resolve_with_context(|node, _, context| {
                let wrapper = NodeWrapper(node);
                if !wrapper.is_container_with_selectable_children() {
                    return None;
                }
                let platform_nodes = node
                    .items(filter)
                    .filter(|item| item.is_selected() == Some(true))
                    .map(|child| context.get_or_create_platform_node(child.id()))
                    .collect::<Vec<Retained<PlatformNode>>>();
                Some(NSArray::from_retained_slice(&platform_nodes))
            })
            .flatten()
        }

        #[unsafe(method(accessibilityFrame))]
        fn frame(&self) -> NSRect {
            self.resolve_with_context(|node, _, context| {
                let view = match context.view.load() {
                    Some(view) => view,
                    None => {
                        return NSRect::ZERO;
                    }
                };

                node.bounding_box().map_or_else(
                    || {
                        if node.is_root() {
                            NSAccessibility::accessibilityFrame(&*view)
                        } else {
                            NSRect::ZERO
                        }
                    },
                    |rect| to_ns_rect(&view, rect),
                )
            })
            .unwrap_or(NSRect::ZERO)
        }

        #[unsafe(method_id(accessibilityRole))]
        fn role(&self) -> Retained<NSAccessibilityRole> {
            self.resolve(ns_role)
                .unwrap_or(unsafe { NSAccessibilityUnknownRole })
                .copy()
        }

        #[unsafe(method_id(accessibilitySubrole))]
        fn sub_role(&self) -> Option<Retained<NSAccessibilitySubrole>> {
            self.resolve(|node| ns_sub_role(node).map(|sub_role| sub_role.copy()))
                .flatten()
        }

        #[unsafe(method_id(accessibilityRoleDescription))]
        fn role_description(&self) -> Option<Retained<NSString>> {
            self.resolve(|node| {
                if let Some(role_description) = node
                    .role_description()
                    .or_else(|| default_role_description(node.role()))
                {
                    Some(NSString::from_str(role_description))
                } else {
                    unsafe { msg_send![super(self), accessibilityRoleDescription] }
                }
            })
            .flatten()
        }

        #[unsafe(method_id(accessibilityIdentifier))]
        fn identifier(&self) -> Option<Retained<NSString>> {
            self.resolve(|node| {
                node.author_id().map(NSString::from_str)
            })
            .flatten()
        }

        #[unsafe(method_id(accessibilityTitle))]
        fn title(&self) -> Option<Retained<NSString>> {
            self.resolve(|node| {
                let wrapper = NodeWrapper(node);
                wrapper.title().map(|title| NSString::from_str(&title))
            })
            .flatten()
        }

        #[unsafe(method_id(accessibilityHelp))]
        fn description(&self) -> Option<Retained<NSString>> {
            self.resolve(|node| {
                let wrapper = NodeWrapper(node);
                wrapper.description().map(|description| NSString::from_str(&description))
            })
            .flatten()
        }

        #[unsafe(method_id(accessibilityPlaceholderValue))]
        fn placeholder(&self) -> Option<Retained<NSString>> {
            self.resolve(|node| {
                let wrapper = NodeWrapper(node);
                wrapper.placeholder().map(NSString::from_str)
            })
            .flatten()
        }

        #[unsafe(method_id(accessibilityValue))]
        fn value(&self) -> Option<Retained<NSObject>> {
            self.resolve(|node| {
                let wrapper = NodeWrapper(node);
                wrapper.value().map(|value| match value {
                    Value::Bool(value) => {
                        Retained::into_super(Retained::into_super(NSNumber::new_bool(value)))
                    }
                    Value::Number(value) => {
                        Retained::into_super(Retained::into_super(NSNumber::new_f64(value)))
                    }
                    Value::String(value) => {
                        Retained::into_super(NSString::from_str(&value))
                    }
                })
            })
            .flatten()
        }

        #[unsafe(method(setAccessibilityValue:))]
        fn set_value(&self, value: Option<&AnyObject>) {
            let Some(value) = value else {
                return;
            };
            if let Some(string) = value.downcast_ref::<NSString>() {
                self.resolve_with_context(|node, tree, context| {
                    if let Some((target_node, target_tree)) = tree.state().locate_node(node.id()) {
                        context.do_action(ActionRequest {
                            action: Action::SetValue,
                            target_tree,
                            target_node,
                            data: Some(ActionData::Value(string.to_string().into())),
                        });
                    }
                });
            } else if let Some(number) = value.downcast_ref::<NSNumber>() {
                self.resolve_with_context(|node, tree, context| {
                    if let Some((target_node, target_tree)) = tree.state().locate_node(node.id()) {
                        context.do_action(ActionRequest {
                            action: Action::SetValue,
                            target_tree,
                            target_node,
                            data: Some(ActionData::NumericValue(number.doubleValue())),
                        });
                    }
                });
            }
        }

        #[unsafe(method_id(accessibilityMinValue))]
        fn min_value(&self) -> Option<Retained<NSNumber>> {
            self.resolve(|node| {
                node.min_numeric_value().map(NSNumber::new_f64)
            })
            .flatten()
        }

        #[unsafe(method_id(accessibilityMaxValue))]
        fn max_value(&self) -> Option<Retained<NSNumber>> {
            self.resolve(|node| {
                node.max_numeric_value().map(NSNumber::new_f64)
            })
            .flatten()
        }

        #[unsafe(method_id(accessibilityURL))]
        fn url(&self) -> Option<Retained<NSURL>> {
            self.resolve(|node| {
                node.supports_url().then(|| node.url()).flatten().and_then(|url| {
                    let ns_string = NSString::from_str(url);
                    NSURL::URLWithString(&ns_string)
                })
            })
            .flatten()
        }

        #[unsafe(method(accessibilityOrientation))]
        fn orientation(&self) -> NSAccessibilityOrientation {
            self.resolve(|node| {
                match node.orientation() {
                    Some(Orientation::Horizontal) => NSAccessibilityOrientation::Horizontal,
                    Some(Orientation::Vertical) => NSAccessibilityOrientation::Vertical,
                    None => NSAccessibilityOrientation::Unknown,
                }
            })
            .unwrap_or(NSAccessibilityOrientation::Unknown)
        }

        #[unsafe(method(isAccessibilityElement))]
        fn is_accessibility_element(&self) -> bool {
            self.resolve(|node| filter(node) == FilterResult::Include)
                .unwrap_or(false)
        }

        #[unsafe(method(isAccessibilityFocused))]
        fn is_focused(&self) -> bool {
            self.resolve(|node| node.is_focused() && can_be_focused(node))
                .unwrap_or(false)
        }

        #[unsafe(method(isAccessibilityEnabled))]
        fn is_enabled(&self) -> bool {
            self.resolve(|node| !node.is_disabled()).unwrap_or(false)
        }

        #[unsafe(method(setAccessibilityFocused:))]
        fn set_focused(&self, focused: bool) {
            self.resolve_with_context(|node, tree, context| {
                if focused {
                    if node.is_focusable(&filter) {
                        if let Some((target_node, target_tree)) = tree.state().locate_node(node.id()) {
                            context.do_action(ActionRequest {
                                action: Action::Focus,
                                target_tree,
                                target_node,
                                data: None,
                            });
                        }
                    }
                } else {
                    let root = tree.state().root();
                    if root.is_focusable(&filter) {
                        if let Some((target_node, target_tree)) = tree.state().locate_node(root.id()) {
                            context.do_action(ActionRequest {
                                action: Action::Focus,
                                target_tree,
                                target_node,
                                data: None,
                            });
                        }
                    }
                }
            });
        }

        #[unsafe(method(accessibilityPerformPress))]
        fn press(&self) -> bool {
            self.resolve_with_context(|node, tree, context| {
                let clickable = node.is_clickable(&filter);
                if clickable {
                    if let Some((target_node, target_tree)) = tree.state().locate_node(node.id()) {
                        context.do_action(ActionRequest {
                            action: Action::Click,
                            target_tree,
                            target_node,
                            data: None,
                        });
                    }
                }
                clickable
            })
            .unwrap_or(false)
        }

        #[unsafe(method(accessibilityPerformIncrement))]
        fn increment(&self) -> bool {
            self.resolve_with_context(|node, tree, context| {
                let supports_increment = node.supports_increment(&filter);
                if supports_increment {
                    if let Some((target_node, target_tree)) = tree.state().locate_node(node.id()) {
                        context.do_action(ActionRequest {
                            action: Action::Increment,
                            target_tree,
                            target_node,
                            data: None,
                        });
                    }
                }
                supports_increment
            })
            .unwrap_or(false)
        }

        #[unsafe(method(accessibilityPerformDecrement))]
        fn decrement(&self) -> bool {
            self.resolve_with_context(|node, tree, context| {
                let supports_decrement = node.supports_decrement(&filter);
                if supports_decrement {
                    if let Some((target_node, target_tree)) = tree.state().locate_node(node.id()) {
                        context.do_action(ActionRequest {
                            action: Action::Decrement,
                            target_tree,
                            target_node,
                            data: None,
                        });
                    }
                }
                supports_decrement
            })
            .unwrap_or(false)
        }

        #[unsafe(method(accessibilityNotifiesWhenDestroyed))]
        fn notifies_when_destroyed(&self) -> bool {
            true
        }

        #[unsafe(method(accessibilityNumberOfCharacters))]
        fn number_of_characters(&self) -> NSInteger {
            self.resolve(|node| {
                if let Some((text, _)) = long_text(node) {
                    let state = drawn_state(node, text);
                    return text.utf16_with(text.len(), state.content_key) as _;
                }
                if node.supports_text_ranges() {
                    node.document_range().end().to_global_utf16_index() as _
                } else {
                    0
                }
            })
            .unwrap_or(0)
        }

        #[unsafe(method_id(accessibilitySelectedText))]
        fn selected_text(&self) -> Option<Retained<NSString>> {
            self.resolve(|node| {
                if let Some((text, s)) = long_text(node) {
                    return Some(NSString::from_str(text.slice(s.anchor.character_index, s.focus.character_index)));
                }
                if node.supports_text_ranges() {
                    if let Some(range) = node.text_selection() {
                        let text = range.text();
                        return Some(NSString::from_str(&text));
                    }
                }
                None
            })
            .flatten()
        }

        #[unsafe(method(accessibilitySelectedTextRange))]
        fn selected_text_range(&self) -> NSRange {
            self.resolve(|node| {
                if let Some((text, s)) = long_text(node) {
                    let state = drawn_state(node, text);
                    return long_ns_range(text, s.anchor.character_index, s.focus.character_index, state.content_key);
                }
                if node.supports_text_ranges() {
                    if let Some(range) = node.text_selection() {
                        return to_ns_range(&range);
                    }
                }
                NSRange::new(0, 0)
            })
            .unwrap_or_else(|| NSRange::new(0, 0))
        }

        #[unsafe(method(accessibilityInsertionPointLineNumber))]
        fn insertion_point_line_number(&self) -> NSInteger {
            self.resolve(|node| {
                if let Some((text, s)) = long_text(node) {
                    let state = drawn_state(node, text);
                    return text.line_of_in(text.clamp(s.focus.character_index), &state) as _;
                }
                if node.supports_text_ranges() {
                    if let Some(pos) = node.text_selection_focus() {
                        return pos.to_line_index() as _;
                    }
                }
                0
            })
            .unwrap_or(0)
        }

        #[unsafe(method(accessibilityRangeForLine:))]
        fn range_for_line(&self, line_index: NSInteger) -> NSRange {
            self.resolve(|node| {
                if let Some((text, _)) = long_text(node) {
                    let state = drawn_state(node, text);
                    let line = usize::try_from(line_index).ok().and_then(|n| text.line_in(n, &state));
                    return line.map_or_else(|| NSRange::new(0, 0), |(a, b)| long_ns_range(text, a, b, state.content_key));
                }
                if node.supports_text_ranges() && line_index >= 0 {
                    if let Some(range) = node.line_range_from_index(line_index as _) {
                        return to_ns_range(&range);
                    }
                }
                NSRange::new(0, 0)
            })
            .unwrap_or_else(|| NSRange::new(0, 0))
        }

        #[unsafe(method(accessibilityRangeForPosition:))]
        fn range_for_position(&self, point: NSPoint) -> NSRange {
            self.resolve_with_context(|node, _, context| {
                let view = match context.view.load() {
                    Some(view) => view,
                    None => {
                        return NSRange::new(0, 0);
                    }
                };

                if let Some((text, s)) = long_text(node) {
                    let state = drawn_state(node, text);
                    let pt = from_ns_point(&view, node, point);
                    let at = byte_at_point(node, text, pt, true).unwrap_or_else(|| text.clamp(s.focus.character_index));
                    return long_ns_range(text, at, text.next(at, Unit::Character), state.content_key);
                }
                if node.supports_text_ranges() {
                    let point = from_ns_point(&view, node, point);
                    let pos = node.text_position_at_point(point);
                    return to_ns_range_for_character(&pos);
                }
                NSRange::new(0, 0)
            })
            .unwrap_or_else(|| NSRange::new(0, 0))
        }

        #[unsafe(method_id(accessibilityStringForRange:))]
        fn string_for_range(&self, range: NSRange) -> Option<Retained<NSString>> {
            self.resolve(|node| {
                if let Some((text, _)) = long_text(node) {
                    let state = drawn_state(node, text);
                    let (a, b) = long_bytes(text, range, state.content_key);
                    return Some(NSString::from_str(text.slice(a, b)));
                }
                if node.supports_text_ranges() {
                    if let Some(range) = from_ns_range(node, range) {
                        let text = range.text();
                        return Some(NSString::from_str(&text));
                    }
                }
                None
            })
            .flatten()
        }

        #[unsafe(method_id(accessibilityAttributedStringForRange:))]
        fn attributed_string_for_range(&self, range: NSRange) -> Option<Retained<NSAttributedString>> {
            self.resolve(|node| {
                if let Some((text, _)) = long_text(node) {
                    let state = drawn_state(node, text);
                    let (a, b) = long_bytes(text, range, state.content_key);
                    let result = NSMutableAttributedString::new();
                    result.beginEditing();
                    let mut cursor = a;
                    for (ea, eb) in spelling_spans(&state.lines) {
                        let ov_start = cursor.max(a.max(ea));
                        let ov_end = b.min(eb);
                        if ov_start >= ov_end {
                            continue;
                        }
                        if cursor < ov_start {
                            let part = attributed_text_part(node, text.slice(cursor, ov_start), false);
                            result.appendAttributedString(&part);
                        }
                        let part = attributed_text_part(node, text.slice(ov_start, ov_end), true);
                        result.appendAttributedString(&part);
                        cursor = ov_end;
                    }
                    if cursor < b {
                        let part = attributed_text_part(node, text.slice(cursor, b), false);
                        result.appendAttributedString(&part);
                    }
                    result.endEditing();
                    return Some(Retained::into_super(result));
                }
                if node.supports_text_ranges() {
                    if let Some(range) = from_ns_range(node, range) {
                        let result = NSMutableAttributedString::new();
                        result.beginEditing();
                        range.traverse_text::<_, ()>(|node, text| {
                            let part = attributed_text_part(
                                &node,
                                text,
                                node.data().is_spelling_error(),
                            );
                            result.appendAttributedString(&part);
                            None
                        });
                        result.endEditing();
                        return Some(Retained::into_super(result));
                    }
                }
                None
            })
            .flatten()
        }

        #[unsafe(method(accessibilityFrameForRange:))]
        fn frame_for_range(&self, range: NSRange) -> NSRect {
            self.resolve_with_context(|node, _, context| {
                let view = match context.view.load() {
                    Some(view) => view,
                    None => {
                        return NSRect::ZERO;
                    }
                };

                if let Some((text, _)) = long_text(node) {
                    let state = drawn_state(node, text);
                    let (a, b) = long_bytes(text, range, state.content_key);
                    let rects = bounding_boxes(node, text, a, b);
                    if let Some(rect) = rects.into_iter().reduce(|r1, r2| r1.union(r2)) {
                        return to_ns_rect(&view, rect);
                    }
                    return NSRect::ZERO;
                }
                if node.supports_text_ranges() {
                    if let Some(range) = from_ns_range(node, range) {
                        let rects = range.bounding_boxes();
                        if let Some(rect) =
                            rects.into_iter().reduce(|rect1, rect2| rect1.union(rect2))
                        {
                            return to_ns_rect(&view, rect);
                        }
                    }
                }
                NSRect::ZERO
            })
            .unwrap_or(NSRect::ZERO)
        }

        #[unsafe(method(accessibilityLineForIndex:))]
        fn line_for_index(&self, index: NSInteger) -> NSInteger {
            self.resolve(|node| {
                if let Some((text, _)) = long_text(node) {
                    let state = drawn_state(node, text);
                    return text.line_of_in(text.from_utf16_with(index.max(0) as _, state.content_key), &state) as _;
                }
                if node.supports_text_ranges() && index >= 0 {
                    if let Some(pos) = node.text_position_from_global_utf16_index(index as _) {
                        return pos.to_line_index() as _;
                    }
                }
                0
            })
            .unwrap_or(0)
        }

        #[unsafe(method(accessibilityRangeForIndex:))]
        fn range_for_index(&self, index: NSInteger) -> NSRange {
            self.resolve(|node| {
                if let Some((text, _)) = long_text(node) {
                    let state = drawn_state(node, text);
                    return long_char(text, index.max(0) as _, state.content_key);
                }
                if node.supports_text_ranges() && index >= 0 {
                    if let Some(pos) = node.text_position_from_global_utf16_index(index as _) {
                        return to_ns_range_for_character(&pos);
                    }
                }
                NSRange::new(0, 0)
            })
            .unwrap_or_else(|| NSRange::new(0, 0))
        }

        #[unsafe(method(accessibilityStyleRangeForIndex:))]
        fn style_range_for_index(&self, index: NSInteger) -> NSRange {
            self.resolve(|node| {
                if let Some((text, _)) = long_text(node) {
                    let state = drawn_state(node, text);
                    let at = text.from_utf16_with(index.max(0) as _, state.content_key);
                    let (span_a, span_b, _) = spelling_run_at(&state.lines, text.len(), at);
                    return long_ns_range(text, span_a, span_b, state.content_key);
                }
                if node.supports_text_ranges() && index >= 0 {
                    if let Some(pos) = node.text_position_from_global_utf16_index(index as _) {
                        let start = if pos.is_format_start() {
                            pos
                        } else {
                            pos.backward_to_format_start()
                        };
                        let end = pos.forward_to_format_end();
                        let mut fmt_range = start.to_degenerate_range();
                        fmt_range.set_end(end);
                        let mut run_start = start.to_global_utf16_index();
                        let mut run_end = end.to_global_utf16_index();
                        let cur = pos.to_global_utf16_index();
                        let want_spelling = pos.inner_node().data().is_spelling_error();
                        let mut at = run_start;
                        let mut past_cur = false;
                        fmt_range.traverse_text::<_, ()>(|run_node, slice| {
                            let len = slice.encode_utf16().count();
                            let next = at + len;
                            let matches = run_node.data().is_spelling_error() == want_spelling;
                            if !past_cur {
                                if next <= cur {
                                    if !matches {
                                        run_start = next;
                                    }
                                } else {
                                    past_cur = true;
                                    if matches {
                                        run_end = next;
                                    } else {
                                        run_end = at;
                                        return Some(());
                                    }
                                }
                            } else if matches {
                                run_end = next;
                            } else {
                                run_end = at;
                                return Some(());
                            }
                            at = next;
                            None
                        });
                        return NSRange::new(run_start, run_end.saturating_sub(run_start));
                    }
                }
                NSRange::new(0, 0)
            })
            .unwrap_or_else(|| NSRange::new(0, 0))
        }

        #[unsafe(method(setAccessibilitySelectedTextRange:))]
        fn set_selected_text_range(&self, range: NSRange) {
            self.resolve_with_context(|node, tree, context| {
                if let Some((text, _)) = long_text(node) {
                    let state = drawn_state(node, text);
                    let (a, b) = long_bytes(text, range, state.content_key);
                    let (target_node, target_tree) = node.locate();
                    let at = |character_index| accesskit::TextPosition { node: target_node, character_index };
                    context.do_action(ActionRequest {
                        action: Action::SetTextSelection,
                        target_tree,
                        target_node,
                        data: Some(ActionData::SetTextSelection(TextSelection { anchor: at(a), focus: at(b) })),
                    });
                    return;
                }
                if node.supports_text_ranges() {
                    if let Some(range) = from_ns_range(node, range) {
                        if let Some((target_node, target_tree)) = tree.state().locate_node(node.id()) {
                            context.do_action(ActionRequest {
                                action: Action::SetTextSelection,
                                target_tree,
                                target_node,
                                data: Some(ActionData::SetTextSelection(range.to_text_selection())),
                            });
                        }
                    }
                }
            });
        }

        #[unsafe(method(isAccessibilityRequired))]
        fn is_required(&self) -> bool {
            self.resolve(|node| node.is_required())
                .unwrap_or(false)
        }

        #[unsafe(method(isAccessibilitySelected))]
        fn is_selected(&self) -> bool {
            self.resolve(|node| {
                let wrapper = NodeWrapper(node);
                wrapper.is_item_like()
                    && node.is_selectable()
                    && node.is_selected().unwrap_or(false)
            })
            .unwrap_or(false)
        }

        #[unsafe(method(setAccessibilitySelected:))]
        fn set_selected(&self, selected: bool) {
            self.resolve_with_context(|node, tree, context| {
                let wrapper = NodeWrapper(node);
                if !node.is_clickable(&filter)
                    || !wrapper.is_item_like()
                    || !node.is_selectable()
                {
                    return;
                }
                if node.is_selected() == Some(selected) {
                    return;
                }
                if let Some((target_node, target_tree)) = tree.state().locate_node(node.id()) {
                    context.do_action(ActionRequest {
                        action: Action::Click,
                        target_tree,
                        target_node,
                        data: None,
                    });
                }
            });
        }

        #[unsafe(method_id(accessibilityAttributeValue:))]
        fn accessibility_attribute_value(&self, attr: &NSString) -> Option<Retained<NSString>> {
            self.resolve(|node| {
                if attr == ns_string!("AXBrailleLabel") && node.has_braille_label() {
                    return Some(NSString::from_str(node.braille_label().unwrap()))
                } else if attr == ns_string!("AXBrailleRoleDescription") && node.has_braille_role_description() {
                    return Some(NSString::from_str(node.braille_role_description().unwrap()))
                } else if attr == ns_string!("AXDOMIdentifier") && node.has_html_id() {
                    return Some(NSString::from_str(node.html_id().unwrap()))
                } else if attr == ns_string!("AXARIACurrent") {
                    return aria_current_str(node).map(NSString::from_str);
                }

                None
            })
            .flatten()
        }

        // Rune (vendor/accesskit_macos.patch): a table cell's rows and columns (`cell_range`).
        #[unsafe(method(accessibilityRowIndexRange))]
        fn row_index_range(&self) -> NSRange {
            self.resolve(|node| cell_range(node, true)).flatten().unwrap_or(NSRange::new(0, 0))
        }

        #[unsafe(method(accessibilityColumnIndexRange))]
        fn column_index_range(&self) -> NSRange {
            self.resolve(|node| cell_range(node, false)).flatten().unwrap_or(NSRange::new(0, 0))
        }

        // Rune (vendor/accesskit_macos.patch): table and grid cell header relations
        // (`AXColumnHeaderUIElements`, `AXRowHeaderUIElements`, and table `AXHeader`).
        #[unsafe(method_id(accessibilityColumnHeaderUIElements))]
        fn column_header_ui_elements(&self) -> Option<Retained<NSArray<PlatformNode>>> {
            self.resolve_with_context(|node, _, context| {
                let headers = table_headers_for_node(node, Role::ColumnHeader)?;
                let platform_nodes = headers
                    .into_iter()
                    .map(|hdr| context.get_or_create_platform_node(hdr.id()))
                    .collect::<Vec<Retained<PlatformNode>>>();
                Some(NSArray::from_retained_slice(&platform_nodes))
            })
            .flatten()
        }

        #[unsafe(method_id(accessibilityRowHeaderUIElements))]
        fn row_header_ui_elements(&self) -> Option<Retained<NSArray<PlatformNode>>> {
            self.resolve_with_context(|node, _, context| {
                let headers = table_headers_for_node(node, Role::RowHeader)?;
                let platform_nodes = headers
                    .into_iter()
                    .map(|hdr| context.get_or_create_platform_node(hdr.id()))
                    .collect::<Vec<Retained<PlatformNode>>>();
                Some(NSArray::from_retained_slice(&platform_nodes))
            })
            .flatten()
        }

        #[unsafe(method_id(accessibilityHeader))]
        fn header(&self) -> Option<Retained<PlatformNode>> {
            self.resolve_with_context(|node, _, context| {
                table_header(node).map(|hdr| context.get_or_create_platform_node(hdr.id()))
            })
            .flatten()
        }

        // Rune (vendor/accesskit_macos.patch): outline and table row attributes (`AXIndex`,
        // `AXDisclosureLevel`, `AXDisclosing`, `AXExpanded`).
        #[unsafe(method(accessibilityIndex))]
        fn row_index(&self) -> NSInteger {
            self.resolve(row_index).flatten().unwrap_or(0)
        }

        #[unsafe(method(accessibilityDisclosureLevel))]
        fn disclosure_level(&self) -> NSInteger {
            self.resolve(disclosure_level).flatten().unwrap_or(0)
        }

        #[unsafe(method(isAccessibilityDisclosed))]
        fn is_disclosed(&self) -> bool {
            self.resolve(|node| {
                is_disclosing_row(node) && node.data().is_expanded().unwrap_or(false)
            })
            .unwrap_or(false)
        }

        #[unsafe(method(setAccessibilityDisclosed:))]
        fn set_disclosed(&self, disclosed: bool) {
            self.resolve_with_context(|node, tree, context| {
                if !is_disclosing_row(node) {
                    return;
                }
                if node.data().is_expanded() == Some(disclosed) {
                    return;
                }
                let action = if disclosed {
                    Action::Expand
                } else {
                    Action::Collapse
                };
                if !node.supports_action(action, &filter) {
                    return;
                }
                if let Some((target_node, target_tree)) = tree.state().locate_node(node.id()) {
                    context.do_action(ActionRequest {
                        action,
                        target_tree,
                        target_node,
                        data: None,
                    });
                }
            });
        }

        #[unsafe(method(isAccessibilityExpanded))]
        fn is_expanded(&self) -> bool {
            self.resolve(|node| {
                is_expandable_control(node) && node.data().is_expanded().unwrap_or(false)
            })
            .unwrap_or(false)
        }

        #[unsafe(method_id(accessibilityRows))]
        fn rows(&self) -> Option<Retained<NSArray<PlatformNode>>> {
            self.resolve_with_context(|node, _, context| {
                if !supports_rows(node) {
                    return None;
                }
                let platform_nodes = container_rows(node)
                    .into_iter()
                    .map(|child| context.get_or_create_platform_node(child.id()))
                    .collect::<Vec<Retained<PlatformNode>>>();
                Some(NSArray::from_retained_slice(&platform_nodes))
            })
            .flatten()
        }

        // Rune (vendor/accesskit_macos.patch): visible rows (`AXVisibleRows`) for outlines,
        // tables, grids, treegrids and listboxes, filtered by visibility and any clipping bounds.
        #[unsafe(method_id(accessibilityVisibleRows))]
        fn visible_rows(&self) -> Option<Retained<NSArray<PlatformNode>>> {
            self.resolve_with_context(|node, _, context| {
                if !is_visible_rows_container(node) {
                    return None;
                }
                let clip = effective_clip_rect(node);
                let platform_nodes = container_rows(node)
                    .into_iter()
                    .filter(|row| is_row_visible(row, clip))
                    .map(|child| context.get_or_create_platform_node(child.id()))
                    .collect::<Vec<Retained<PlatformNode>>>();
                Some(NSArray::from_retained_slice(&platform_nodes))
            })
            .flatten()
        }

        #[unsafe(method_id(accessibilitySelectedRows))]
        fn selected_rows(&self) -> Option<Retained<NSArray<PlatformNode>>> {
            self.resolve_with_context(|node, _, context| {
                let wrapper = NodeWrapper(node);
                if !wrapper.is_container_with_selectable_children() {
                    return None;
                }
                let platform_nodes = container_rows(node)
                    .into_iter()
                    .filter(|item| item.is_selected() == Some(true))
                    .map(|child| context.get_or_create_platform_node(child.id()))
                    .collect::<Vec<Retained<PlatformNode>>>();
                Some(NSArray::from_retained_slice(&platform_nodes))
            })
            .flatten()
        }

        #[unsafe(method(accessibilityPerformPick))]
        fn pick(&self) -> bool {
            self.resolve_with_context(|node, tree, context| {
                let wrapper = NodeWrapper(node);
                let selectable = node.is_clickable(&filter)
                    && wrapper.is_item_like()
                    && node.is_selectable();
                if selectable {
                    if let Some((target_node, target_tree)) = tree.state().locate_node(node.id()) {
                        context.do_action(ActionRequest {
                            action: Action::Click,
                            target_tree,
                            target_node,
                            data: None,
                        });
                    }
                }
                selectable
            })
            .unwrap_or(false)
        }

        #[unsafe(method_id(accessibilityLinkedUIElements))]
        fn linked_ui_elements(&self) -> Option<Retained<NSArray<PlatformNode>>> {
            self.resolve_with_context(|node, _, context| {
                let platform_nodes: Vec<Retained<PlatformNode>> = node
                    .controls()
                    .filter(|controlled| filter(controlled) == FilterResult::Include)
                    .map(|controlled| context.get_or_create_platform_node(controlled.id()))
                    .collect();
                if platform_nodes.is_empty() {
                    None
                } else {
                    Some(NSArray::from_retained_slice(&platform_nodes))
                }
            })
            .flatten()
        }

        #[unsafe(method_id(accessibilityTabs))]
        fn tabs(&self) -> Option<Retained<NSArray<PlatformNode>>> {
            self.resolve_with_context(|node, _, context| {
                if node.role() != Role::TabList {
                    return None;
                }
                let platform_nodes = node
                    .filtered_children(filter)
                    .filter(|child| child.role() == Role::Tab)
                    .map(|tab| context.get_or_create_platform_node(tab.id()))
                    .collect::<Vec<Retained<PlatformNode>>>();
                Some(NSArray::from_retained_slice(&platform_nodes))
            })
            .flatten()
        }

        #[unsafe(method(isAccessibilityModal))]
        fn is_modal(&self) -> bool {
            self.resolve(|node| node.is_modal())
                .unwrap_or(false)
        }

        // We discovered through experimentation that when mixing the newer
        // NSAccessibility protocols with the older informal protocol,
        // the platform uses both protocols to discover which actions are
        // available and then perform actions. That means our implementation
        // of the legacy methods below only needs to cover actions not already
        // handled by the newer methods.

        // Rune (vendor/accesskit_macos.patch): expose AccessKit custom actions to VoiceOver's
        // Actions rotor as `NSAccessibilityCustomAction` entries.
        #[unsafe(method_id(accessibilityCustomActions))]
        fn custom_actions(&self) -> Option<Retained<NSArray<NSAccessibilityCustomAction>>> {
            self.resolve(|node| {
                let custom_actions = node.data().custom_actions();
                if !node.supports_action(Action::CustomAction, &filter)
                    || custom_actions.is_empty()
                {
                    if let Ok(mut targets) = self.ivars().custom_action_targets.try_borrow_mut() {
                        targets.clear();
                    }
                    return None;
                }
                let mut actions = Vec::with_capacity(custom_actions.len());
                let Ok(mut stored) = self.ivars().custom_action_targets.try_borrow_mut() else {
                    return None;
                };
                stored.retain(|id, _| custom_actions.iter().any(|ca| ca.id == *id));
                for ca in custom_actions {
                    let target_obj = stored.entry(ca.id).or_insert_with(|| {
                        Retained::into_super(CustomActionTarget::new(
                            self.ivars().context.clone(),
                            self.ivars().node_id,
                            ca.id,
                        ))
                    });
                    let name = NSString::from_str(&ca.description);
                    let action = unsafe {
                        NSAccessibilityCustomAction::initWithName_target_selector(
                            NSAccessibilityCustomAction::alloc(),
                            &name,
                            ProtocolObject::from_ref(&**target_obj),
                            sel!(performCustomAction),
                        )
                    };
                    actions.push(action);
                }
                Some(NSArray::from_retained_slice(&actions))
            })
            .flatten()
        }

        #[unsafe(method_id(accessibilityActionNames))]
        fn action_names(&self) -> Retained<NSArray<NSString>> {
            let mut result = vec![];
            self.resolve(|node| {
                if node.supports_action(Action::ScrollIntoView, &filter) {
                    result.push(ns_string!(SCROLL_TO_VISIBLE_ACTION).copy());
                }
                for (name, action) in scroll_page_actions() {
                    if supports_scroll_page_action(node, action) {
                        result.push(name.copy());
                    }
                }
            });
            NSArray::from_retained_slice(&result)
        }

        #[unsafe(method(accessibilityPerformAction:))]
        fn perform_action(&self, action: &NSString) {
            self.resolve_with_context(|node, tree, context| {
                if action == ns_string!(SCROLL_TO_VISIBLE_ACTION) {
                    if let Some((target_node, target_tree)) = tree.state().locate_node(node.id()) {
                        context.do_action(ActionRequest {
                            action: Action::ScrollIntoView,
                            target_tree,
                            target_node,
                            data: None,
                        });
                    }
                } else if let Some((_, ak_action)) = scroll_page_actions()
                    .into_iter()
                    .find(|(name, _)| action == *name)
                {
                    if supports_scroll_page_action(node, ak_action) {
                        if let Some((target_node, target_tree)) = tree.state().locate_node(node.id())
                        {
                            context.do_action(ActionRequest {
                                action: ak_action,
                                target_tree,
                                target_node,
                                data: Some(ActionData::ScrollUnit(ScrollUnit::Page)),
                            });
                        }
                    }
                }
            });
        }

        #[unsafe(method(isAccessibilitySelectorAllowed:))]
        fn is_selector_allowed(&self, selector: Sel) -> bool {
            self.resolve(|node| {
                if selector == sel!(setAccessibilityFocused:) {
                    return node.is_focusable(&filter);
                }
                if selector == sel!(accessibilityPerformPress) {
                    return node.is_clickable(&filter);
                }
                if selector == sel!(accessibilityPerformIncrement) {
                    return node.supports_increment(&filter);
                }
                if selector == sel!(accessibilityPerformDecrement) {
                    return node.supports_decrement(&filter);
                }
                if selector == sel!(accessibilityNumberOfCharacters)
                    || selector == sel!(accessibilitySelectedText)
                    || selector == sel!(accessibilitySelectedTextRange)
                    || selector == sel!(accessibilityInsertionPointLineNumber)
                    || selector == sel!(accessibilityRangeForLine:)
                    || selector == sel!(accessibilityRangeForPosition:)
                    || selector == sel!(accessibilityStringForRange:)
                    || selector == sel!(accessibilityAttributedStringForRange:)
                    || selector == sel!(accessibilityFrameForRange:)
                    || selector == sel!(accessibilityLineForIndex:)
                    || selector == sel!(accessibilityRangeForIndex:)
                    || selector == sel!(accessibilityStyleRangeForIndex:)
                    || selector == sel!(setAccessibilitySelectedTextRange:)
                {
                    return node.supports_text_ranges() || long_text(node).is_some();
                }
                if selector == sel!(setAccessibilityValue:) {
                    return (node.supports_text_ranges() && !node.is_read_only()) || node.supports_action(Action::SetValue, &filter);
                }
                if selector == sel!(isAccessibilitySelected) {
                    let wrapper = NodeWrapper(node);
                    return wrapper.is_item_like();
                }
                if selector == sel!(accessibilityRows) {
                    return supports_rows(node);
                }
                if selector == sel!(accessibilityVisibleRows) {
                    return is_visible_rows_container(node);
                }
                if selector == sel!(accessibilitySelectedRows) {
                    let wrapper = NodeWrapper(node);
                    return wrapper.is_container_with_selectable_children();
                }
                if selector == sel!(accessibilityIndex) {
                    return row_index(node).is_some();
                }
                if selector == sel!(accessibilityDisclosureLevel) {
                    return disclosure_level(node).is_some();
                }
                if selector == sel!(isAccessibilityDisclosed) {
                    return is_disclosing_row(node);
                }
                if selector == sel!(setAccessibilityDisclosed:) {
                    return supports_disclosing_action(node);
                }
                if selector == sel!(isAccessibilityExpanded) {
                    return is_expandable_control(node);
                }
                if selector == sel!(setAccessibilitySelected:)
                    || selector == sel!(accessibilityPerformPick)
                {
                    let wrapper = NodeWrapper(node);
                    return node.is_clickable(&filter)
                        && wrapper.is_item_like()
                        && node.is_selectable();
                }
                if selector == sel!(accessibilityTabs) {
                    return node.role() == Role::TabList;
                }
                if selector == sel!(isAccessibilityModal) {
                    return node.is_dialog();
                }
                if selector == sel!(accessibilityAttributeValue:) {
                    return node.has_braille_label()
                        || node.has_braille_role_description()
                        || node.has_html_id()
                        || aria_current_str(node).is_some()
                }
                if selector == sel!(accessibilityURL) {
                    return node.supports_url();
                }
                if selector == sel!(accessibilityCustomActions) {
                    return node.supports_action(Action::CustomAction, &filter)
                        && !node.data().custom_actions().is_empty();
                }
                if selector == sel!(accessibilityRowIndexRange) {
                    return cell_range(node, true).is_some();
                }
                if selector == sel!(accessibilityColumnIndexRange) {
                    return cell_range(node, false).is_some();
                }
                if selector == sel!(accessibilityColumnHeaderUIElements)
                    || selector == sel!(accessibilityRowHeaderUIElements)
                {
                    return supports_table_headers(node);
                }
                if selector == sel!(accessibilityHeader) {
                    return table_header(node).is_some();
                }
                selector == sel!(accessibilityParent)
                    || selector == sel!(accessibilityChildren)
                    || selector == sel!(accessibilityChildrenInNavigationOrder)
                    || selector == sel!(accessibilitySelectedChildren)
                    || selector == sel!(accessibilityFrame)
                    || selector == sel!(accessibilityRole)
                    || selector == sel!(accessibilitySubrole)
                    || selector == sel!(isAccessibilityEnabled)
                    || selector == sel!(accessibilityWindow)
                    || selector == sel!(accessibilityTopLevelUIElement)
                    || selector == sel!(accessibilityLinkedUIElements)
                    || selector == sel!(accessibilityRoleDescription)
                    || selector == sel!(accessibilityIdentifier)
                    || selector == sel!(accessibilityTitle)
                    || selector == sel!(accessibilityHelp)
                    || selector == sel!(accessibilityPlaceholderValue)
                    || selector == sel!(accessibilityValue)
                    || selector == sel!(accessibilityMinValue)
                    || selector == sel!(accessibilityMaxValue)
                    || selector == sel!(isAccessibilityRequired)
                    || selector == sel!(accessibilityOrientation)
                    || selector == sel!(isAccessibilityElement)
                    || selector == sel!(isAccessibilityFocused)
                    || selector == sel!(accessibilityNotifiesWhenDestroyed)
                    || selector == sel!(isAccessibilitySelectorAllowed:)
                    || selector == sel!(accessibilityActionNames)
                    || selector == sel!(accessibilityPerformAction:)
            })
            .unwrap_or(false)
        }
    }
);

impl PlatformNode {
    pub(crate) fn new(context: Weak<Context>, node_id: FullNodeId) -> Retained<Self> {
        let this = Self::alloc().set_ivars(PlatformNodeIvars {
            context,
            node_id,
            custom_action_targets: RefCell::new(HashMap::new()),
            #[cfg(test)]
            owner_thread: std::thread::current().id(),
        });

        unsafe { msg_send![super(this), init] }
    }

    #[inline]
    fn on_main_thread(&self) -> bool {
        #[cfg(not(test))]
        {
            MainThreadMarker::new().is_some()
        }
        #[cfg(test)]
        {
            MainThreadMarker::new().is_some()
                || std::thread::current().id() == self.ivars().owner_thread
        }
    }

    fn resolve_with_context<F, T>(&self, f: F) -> Option<T>
    where
        F: FnOnce(&NodeRef, &Tree, &Rc<Context>) -> T,
    {
        // Rune (vendor/accesskit_macos.patch): never touch non-Send Rc/Weak/RefCell ivars
        // if AppKit queries a PlatformNode selector off the main thread.
        if !self.on_main_thread() {
            return None;
        }
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let context = self.ivars().context.upgrade()?;
            // Rune (vendor/accesskit_macos.patch): record external PlatformNode selector activity.
            crate::subclass::note_ax_query(&context.last_ax_query_ms);
            let tree = context.tree.borrow();
            let state = tree.state();
            let node = state.node_by_id(self.ivars().node_id)?;
            Some(f(&node, &tree, &context))
        }))
        .ok()
        .flatten()
    }

    fn resolve<F, T>(&self, f: F) -> Option<T>
    where
        F: FnOnce(&NodeRef) -> T,
    {
        self.resolve_with_context(|node, _, _| f(node))
    }

    fn children_internal(&self) -> Option<Retained<NSArray<PlatformNode>>> {
        self.resolve_with_context(|node, _, context| {
            let platform_nodes = node
                .filtered_children(filter)
                .map(|child| context.get_or_create_platform_node(child.id()))
                .collect::<Vec<Retained<PlatformNode>>>();
            NSArray::from_retained_slice(&platform_nodes)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::ActionHandlerWrapper;
    use accesskit::{ActionHandler, Node, NodeId, TreeId, TreeInfo, TreeUpdate};
    use objc2::{ClassType, msg_send, rc::Weak, runtime::Bool};

    struct RecordingActions(Rc<RefCell<Vec<ActionRequest>>>);

    impl ActionHandler for RecordingActions {
        fn do_action(&mut self, request: ActionRequest) {
            self.0.borrow_mut().push(request);
        }
    }

    fn make_context(update: TreeUpdate) -> (Rc<Context>, Rc<RefCell<Vec<ActionRequest>>>) {
        let actions = Rc::new(RefCell::new(Vec::new()));
        let tree = Tree::new(update, true);
        let ctx = Context::new(
            Weak::default(),
            tree,
            Rc::new(ActionHandlerWrapper::new(RecordingActions(Rc::clone(&actions)))),
            unsafe { MainThreadMarker::new_unchecked() },
        );
        (ctx, actions)
    }

    fn find_full_id(node: NodeRef<'_>, target: NodeId) -> Option<FullNodeId> {
        if node.locate().0 == target {
            return Some(node.id());
        }
        for child in node.children() {
            if let Some(found) = find_full_id(child, target) {
                return Some(found);
            }
        }
        None
    }

    fn platform_node(ctx: &Rc<Context>, target: NodeId) -> Retained<PlatformNode> {
        let id = {
            let tree = ctx.tree.borrow();
            find_full_id(tree.state().root(), target)
                .unwrap_or_else(|| panic!("missing node {target:?}"))
        };
        ctx.get_or_create_platform_node(id)
    }

    fn allowed(node: &PlatformNode, selector: Sel) -> bool {
        let ok: Bool = unsafe { msg_send![node, isAccessibilitySelectorAllowed: selector] };
        ok.as_bool()
    }

    fn ax_index(node: &PlatformNode) -> NSInteger {
        unsafe { msg_send![node, accessibilityIndex] }
    }

    fn ax_disclosure_level(node: &PlatformNode) -> NSInteger {
        unsafe { msg_send![node, accessibilityDisclosureLevel] }
    }

    fn ax_disclosed(node: &PlatformNode) -> bool {
        let ok: Bool = unsafe { msg_send![node, isAccessibilityDisclosed] };
        ok.as_bool()
    }

    fn set_ax_disclosed(node: &PlatformNode, disclosed: bool) {
        unsafe {
            let () = msg_send![node, setAccessibilityDisclosed: Bool::new(disclosed)];
        }
    }

    fn ax_expanded(node: &PlatformNode) -> bool {
        let ok: Bool = unsafe { msg_send![node, isAccessibilityExpanded] };
        ok.as_bool()
    }

    fn ax_rows(node: &PlatformNode) -> Option<Retained<NSArray<PlatformNode>>> {
        unsafe { msg_send![node, accessibilityRows] }
    }

    fn ax_visible_rows(node: &PlatformNode) -> Option<Retained<NSArray<PlatformNode>>> {
        unsafe { msg_send![node, accessibilityVisibleRows] }
    }

    fn ax_selected_rows(node: &PlatformNode) -> Option<Retained<NSArray<PlatformNode>>> {
        unsafe { msg_send![node, accessibilitySelectedRows] }
    }

    fn ax_column_header_ui_elements(node: &PlatformNode) -> Option<Retained<NSArray<PlatformNode>>> {
        unsafe { msg_send![node, accessibilityColumnHeaderUIElements] }
    }

    fn ax_row_header_ui_elements(node: &PlatformNode) -> Option<Retained<NSArray<PlatformNode>>> {
        unsafe { msg_send![node, accessibilityRowHeaderUIElements] }
    }

    fn ax_header(node: &PlatformNode) -> Option<Retained<PlatformNode>> {
        unsafe { msg_send![node, accessibilityHeader] }
    }

    fn node_id_of(node: &PlatformNode, ctx: &Rc<Context>) -> NodeId {
        let tree = ctx.tree.borrow();
        tree.state().locate_node(node.ivars().node_id).unwrap().0
    }

    fn row_ids(rows: &NSArray<PlatformNode>, ctx: &Rc<Context>) -> Vec<NodeId> {
        let tree = ctx.tree.borrow();
        let state = tree.state();
        (0..rows.len())
            .map(|i| {
                let r = rows.objectAtIndex(i);
                state.locate_node(r.ivars().node_id).unwrap().0
            })
            .collect()
    }

    #[test]
    fn outline_rows_answer_index_disclosure_level_disclosing_and_visible_rows() {
        let mut root = Node::new(Role::Window);
        root.set_children(vec![NodeId(1), NodeId(10), NodeId(11), NodeId(12), NodeId(13)]);

        let mut tree = Node::new(Role::Tree);
        tree.set_children(vec![NodeId(2), NodeId(3), NodeId(4), NodeId(5)]);

        let mut r0 = Node::new(Role::TreeItem);
        r0.set_level(0);
        r0.set_expanded(true);
        r0.set_selected(true);
        r0.add_action(Action::Collapse);

        let mut r1 = Node::new(Role::TreeItem);
        r1.set_level(1);

        let mut r2 = Node::new(Role::TreeItem);
        r2.set_level(1);
        r2.set_expanded(false);
        r2.add_action(Action::Expand);

        let mut r3 = Node::new(Role::TreeItem);
        r3.set_level(0);

        let mut heading = Node::new(Role::Heading);
        heading.set_level(1);

        let mut disclosure_btn = Node::new(Role::Button);
        disclosure_btn.set_expanded(true);

        let plain_btn = Node::new(Role::Button);

        let mut orphan_item = Node::new(Role::TreeItem);
        orphan_item.set_level(0);

        let (ctx, actions) = make_context(TreeUpdate {
            nodes: vec![
                (NodeId(0), root),
                (NodeId(1), tree),
                (NodeId(2), r0),
                (NodeId(3), r1),
                (NodeId(4), r2),
                (NodeId(5), r3),
                (NodeId(10), heading),
                (NodeId(11), disclosure_btn),
                (NodeId(12), plain_btn),
                (NodeId(13), orphan_item),
            ],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(2),
        });

        let outline = platform_node(&ctx, NodeId(1));
        assert!(allowed(&outline, sel!(accessibilityRows)));
        assert!(allowed(&outline, sel!(accessibilityVisibleRows)));
        assert!(allowed(&outline, sel!(accessibilitySelectedRows)));
        assert!(!allowed(&outline, sel!(accessibilityIndex)));
        assert!(!allowed(&outline, sel!(accessibilityDisclosureLevel)));
        assert!(!allowed(&outline, sel!(isAccessibilityDisclosed)));
        assert!(!allowed(&outline, sel!(isAccessibilityExpanded)));

        let all_rows = ax_rows(&outline).expect("AXRows");
        let vis_rows = ax_visible_rows(&outline).expect("AXVisibleRows");
        let sel_rows = ax_selected_rows(&outline).expect("AXSelectedRows");
        let expected = vec![NodeId(2), NodeId(3), NodeId(4), NodeId(5)];
        assert_eq!(row_ids(&all_rows, &ctx), expected);
        assert_eq!(row_ids(&vis_rows, &ctx), expected);
        assert_eq!(row_ids(&sel_rows, &ctx), vec![NodeId(2)]);

        // Row 0: expanded top-level branch (level 0, index 0).
        let n0 = platform_node(&ctx, NodeId(2));
        assert!(allowed(&n0, sel!(accessibilityIndex)));
        assert!(allowed(&n0, sel!(accessibilityDisclosureLevel)));
        assert!(allowed(&n0, sel!(isAccessibilityDisclosed)));
        assert!(allowed(&n0, sel!(setAccessibilityDisclosed:)));
        assert!(!allowed(&n0, sel!(isAccessibilityExpanded)));
        assert!(!allowed(&n0, sel!(accessibilityVisibleRows)));
        assert_eq!(ax_index(&n0), 0);
        assert_eq!(ax_disclosure_level(&n0), 0);
        assert!(ax_disclosed(&n0));

        // Row 1: leaf child (level 1, index 1) — not disclosing, not expanded.
        let n1 = platform_node(&ctx, NodeId(3));
        assert!(allowed(&n1, sel!(accessibilityIndex)));
        assert!(allowed(&n1, sel!(accessibilityDisclosureLevel)));
        assert!(!allowed(&n1, sel!(isAccessibilityDisclosed)));
        assert!(!allowed(&n1, sel!(setAccessibilityDisclosed:)));
        assert!(!allowed(&n1, sel!(isAccessibilityExpanded)));
        assert_eq!(ax_index(&n1), 1);
        assert_eq!(ax_disclosure_level(&n1), 1);

        // Row 2: collapsed child branch (level 1, index 2).
        let n2 = platform_node(&ctx, NodeId(4));
        assert!(allowed(&n2, sel!(isAccessibilityDisclosed)));
        assert!(allowed(&n2, sel!(setAccessibilityDisclosed:)));
        assert!(!allowed(&n2, sel!(isAccessibilityExpanded)));
        assert_eq!(ax_index(&n2), 2);
        assert_eq!(ax_disclosure_level(&n2), 1);
        assert!(!ax_disclosed(&n2));

        // Row 3: top-level leaf (level 0, index 3).
        let n3 = platform_node(&ctx, NodeId(5));
        assert_eq!(ax_index(&n3), 3);
        assert_eq!(ax_disclosure_level(&n3), 0);

        // Setting AXDisclosing dispatches Collapse / Expand only on state change.
        set_ax_disclosed(&n0, true);
        assert!(actions.borrow().is_empty());
        set_ax_disclosed(&n0, false);
        set_ax_disclosed(&n2, true);
        let recorded: Vec<(NodeId, Action)> = actions
            .borrow()
            .iter()
            .map(|r| (r.target_node, r.action))
            .collect();
        assert_eq!(
            recorded,
            vec![(NodeId(2), Action::Collapse), (NodeId(4), Action::Expand)]
        );

        // Heading with level does NOT claim AXDisclosureLevel or AXIndex.
        let h = platform_node(&ctx, NodeId(10));
        assert!(!allowed(&h, sel!(accessibilityDisclosureLevel)));
        assert!(!allowed(&h, sel!(accessibilityIndex)));
        assert!(!allowed(&h, sel!(isAccessibilityDisclosed)));
        assert!(!allowed(&h, sel!(isAccessibilityExpanded)));

        // Non-row expandable button claims AXExpanded, not AXDisclosing.
        let db = platform_node(&ctx, NodeId(11));
        assert!(allowed(&db, sel!(isAccessibilityExpanded)));
        assert!(ax_expanded(&db));
        assert!(!allowed(&db, sel!(isAccessibilityDisclosed)));
        assert!(!allowed(&db, sel!(accessibilityIndex)));
        assert!(!allowed(&db, sel!(accessibilityDisclosureLevel)));

        // Plain button claims none of these selectors.
        let pb = platform_node(&ctx, NodeId(12));
        assert!(!allowed(&pb, sel!(isAccessibilityExpanded)));
        assert!(!allowed(&pb, sel!(isAccessibilityDisclosed)));
        assert!(!allowed(&pb, sel!(accessibilityIndex)));
        assert!(!allowed(&pb, sel!(accessibilityDisclosureLevel)));
        assert!(!allowed(&pb, sel!(accessibilityVisibleRows)));

        // Orphan TreeItem outside any Tree has no AXIndex.
        let orphan = platform_node(&ctx, NodeId(13));
        assert!(!allowed(&orphan, sel!(accessibilityIndex)));
        assert!(allowed(&orphan, sel!(accessibilityDisclosureLevel)));
    }

    #[test]
    fn clipped_outline_filters_visible_rows_by_viewport_and_hidden_state() {
        let mut root = Node::new(Role::Window);
        root.set_children(vec![NodeId(1)]);

        let mut scroll = Node::new(Role::ScrollView);
        scroll.set_clips_children();
        scroll.set_bounds(Rect::new(0.0, 0.0, 200.0, 40.0));
        scroll.set_children(vec![NodeId(2)]);

        let mut tree = Node::new(Role::Tree);
        tree.set_bounds(Rect::new(0.0, -20.0, 200.0, 80.0));
        tree.set_children(vec![NodeId(3), NodeId(4), NodeId(5), NodeId(6), NodeId(7)]);

        let row_at = |y0: f64, y1: f64| {
            let mut n = Node::new(Role::TreeItem);
            n.set_level(0);
            n.set_bounds(Rect::new(0.0, y0, 200.0, y1));
            n
        };
        let r_above = row_at(-20.0, 0.0);
        let r_vis1 = row_at(0.0, 20.0);
        let mut r_hidden_focused = row_at(10.0, 30.0);
        r_hidden_focused.set_hidden();
        let r_vis2 = row_at(20.0, 40.0);
        let r_below = row_at(40.0, 60.0);

        let (ctx, _) = make_context(TreeUpdate {
            nodes: vec![
                (NodeId(0), root),
                (NodeId(1), scroll),
                (NodeId(2), tree),
                (NodeId(3), r_above),
                (NodeId(4), r_vis1),
                (NodeId(5), r_hidden_focused),
                (NodeId(6), r_vis2),
                (NodeId(7), r_below),
            ],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(5),
        });

        let outline = platform_node(&ctx, NodeId(2));
        let all = ax_rows(&outline).expect("AXRows");
        assert_eq!(
            row_ids(&all, &ctx),
            vec![NodeId(3), NodeId(4), NodeId(5), NodeId(6), NodeId(7)]
        );
        let vis = ax_visible_rows(&outline).expect("AXVisibleRows");
        assert_eq!(row_ids(&vis, &ctx), vec![NodeId(4), NodeId(6)]);
    }

    #[test]
    fn treegrid_and_table_rows_expose_index_level_disclosing_and_visible_rows() {
        let mut root = Node::new(Role::Window);
        root.set_children(vec![NodeId(1), NodeId(20)]);

        let mut tg = Node::new(Role::TreeGrid);
        tg.set_children(vec![NodeId(2), NodeId(3)]);

        let mut header = Node::new(Role::Row);
        header.set_children(vec![NodeId(4)]);
        let hdr_cell = Node::new(Role::ColumnHeader);

        let mut body = Node::new(Role::RowGroup);
        body.set_children(vec![NodeId(5), NodeId(6)]);

        let mut row1 = Node::new(Role::Row);
        row1.set_level(0);
        row1.set_expanded(true);
        row1.set_selected(true);

        let mut row2 = Node::new(Role::Row);
        row2.set_level(1);
        row2.set_row_index(42);

        let mut list = Node::new(Role::ListBox);
        list.set_children(vec![NodeId(21)]);
        let opt = Node::new(Role::ListBoxOption);

        let (ctx, _) = make_context(TreeUpdate {
            nodes: vec![
                (NodeId(0), root),
                (NodeId(1), tg),
                (NodeId(2), header),
                (NodeId(3), body),
                (NodeId(4), hdr_cell),
                (NodeId(5), row1),
                (NodeId(6), row2),
                (NodeId(20), list),
                (NodeId(21), opt),
            ],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(5),
        });

        let grid = platform_node(&ctx, NodeId(1));
        assert!(allowed(&grid, sel!(accessibilityRows)));
        assert!(allowed(&grid, sel!(accessibilityVisibleRows)));
        assert_eq!(
            row_ids(&ax_rows(&grid).unwrap(), &ctx),
            vec![NodeId(2), NodeId(5), NodeId(6)]
        );
        assert_eq!(
            row_ids(&ax_selected_rows(&grid).unwrap(), &ctx),
            vec![NodeId(5)]
        );

        let hdr = platform_node(&ctx, NodeId(2));
        assert_eq!(ax_index(&hdr), 0);
        assert!(!allowed(&hdr, sel!(accessibilityDisclosureLevel)));
        assert!(!allowed(&hdr, sel!(isAccessibilityDisclosed)));

        let r1 = platform_node(&ctx, NodeId(5));
        assert_eq!(ax_index(&r1), 1);
        assert_eq!(ax_disclosure_level(&r1), 0);
        assert!(allowed(&r1, sel!(isAccessibilityDisclosed)));
        assert!(ax_disclosed(&r1));

        // Explicit virtual row_index overrides mounted position.
        let r2 = platform_node(&ctx, NodeId(6));
        assert_eq!(ax_index(&r2), 42);
        assert_eq!(ax_disclosure_level(&r2), 1);
        assert!(!allowed(&r2, sel!(isAccessibilityDisclosed)));

        // ListBox exposes AXVisibleRows with its options.
        let lb = platform_node(&ctx, NodeId(20));
        assert!(allowed(&lb, sel!(accessibilityVisibleRows)));
        assert_eq!(row_ids(&ax_visible_rows(&lb).unwrap(), &ctx), vec![NodeId(21)]);
    }

    #[test]
    fn nested_tree_items_compute_preorder_index_and_implicit_depth() {
        let mut root = Node::new(Role::Window);
        root.set_children(vec![NodeId(1)]);
        let mut tree = Node::new(Role::Tree);
        tree.set_children(vec![NodeId(2), NodeId(5)]);
        let mut a = Node::new(Role::TreeItem);
        a.set_children(vec![NodeId(3)]);
        let mut a1 = Node::new(Role::TreeItem);
        a1.set_children(vec![NodeId(4)]);
        let a1a = Node::new(Role::TreeItem);
        let b = Node::new(Role::TreeItem);

        let (ctx, _) = make_context(TreeUpdate {
            nodes: vec![
                (NodeId(0), root),
                (NodeId(1), tree),
                (NodeId(2), a),
                (NodeId(3), a1),
                (NodeId(4), a1a),
                (NodeId(5), b),
            ],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(2),
        });

        let outline = platform_node(&ctx, NodeId(1));
        assert_eq!(
            row_ids(&ax_rows(&outline).unwrap(), &ctx),
            vec![NodeId(2), NodeId(3), NodeId(4), NodeId(5)]
        );
        assert_eq!(
            (ax_index(&platform_node(&ctx, NodeId(2))), ax_disclosure_level(&platform_node(&ctx, NodeId(2)))),
            (0, 0)
        );
        assert_eq!(
            (ax_index(&platform_node(&ctx, NodeId(3))), ax_disclosure_level(&platform_node(&ctx, NodeId(3)))),
            (1, 1)
        );
        assert_eq!(
            (ax_index(&platform_node(&ctx, NodeId(4))), ax_disclosure_level(&platform_node(&ctx, NodeId(4)))),
            (2, 2)
        );
        assert_eq!(
            (ax_index(&platform_node(&ctx, NodeId(5))), ax_disclosure_level(&platform_node(&ctx, NodeId(5)))),
            (3, 0)
        );
    }

    #[test]
    fn table_cells_expose_column_and_row_headers_and_table_ax_header() {
        let mut root = Node::new(Role::Window);
        root.set_children(vec![NodeId(1), NodeId(20), NodeId(30), NodeId(40), NodeId(41)]);

        let mut table = Node::new(Role::Table);
        table.set_children(vec![NodeId(2), NodeId(6), NodeId(10)]);

        let mut hdr_row = Node::new(Role::Row);
        hdr_row.set_children(vec![NodeId(3), NodeId(4), NodeId(5)]);
        let col_h0 = Node::new(Role::ColumnHeader);
        let col_h1 = Node::new(Role::ColumnHeader);
        let col_h2 = Node::new(Role::ColumnHeader);

        let mut row1 = Node::new(Role::Row);
        row1.set_children(vec![NodeId(7), NodeId(8), NodeId(9)]);
        let row_h1 = Node::new(Role::RowHeader);
        let cell_1_1 = Node::new(Role::Cell);
        let cell_1_2 = Node::new(Role::Cell);

        let mut row2 = Node::new(Role::Row);
        row2.set_children(vec![NodeId(11), NodeId(12), NodeId(13)]);
        let row_h2 = Node::new(Role::RowHeader);
        let cell_2_1 = Node::new(Role::Cell);
        let cell_2_2 = Node::new(Role::Cell);

        let mut headerless = Node::new(Role::Table);
        headerless.set_children(vec![NodeId(21)]);
        let mut hl_row = Node::new(Role::Row);
        hl_row.set_children(vec![NodeId(22)]);
        let hl_cell = Node::new(Role::Cell);

        let mut layout_table = Node::new(Role::LayoutTable);
        layout_table.set_children(vec![NodeId(31)]);
        let mut lt_row = Node::new(Role::LayoutTableRow);
        lt_row.set_children(vec![NodeId(32)]);
        let lt_cell = Node::new(Role::LayoutTableCell);

        let orphan_cell = Node::new(Role::Cell);
        let plain_btn = Node::new(Role::Button);

        let (ctx, _) = make_context(TreeUpdate {
            nodes: vec![
                (NodeId(0), root),
                (NodeId(1), table),
                (NodeId(2), hdr_row),
                (NodeId(3), col_h0),
                (NodeId(4), col_h1),
                (NodeId(5), col_h2),
                (NodeId(6), row1),
                (NodeId(7), row_h1),
                (NodeId(8), cell_1_1),
                (NodeId(9), cell_1_2),
                (NodeId(10), row2),
                (NodeId(11), row_h2),
                (NodeId(12), cell_2_1),
                (NodeId(13), cell_2_2),
                (NodeId(20), headerless),
                (NodeId(21), hl_row),
                (NodeId(22), hl_cell),
                (NodeId(30), layout_table),
                (NodeId(31), lt_row),
                (NodeId(32), lt_cell),
                (NodeId(40), orphan_cell),
                (NodeId(41), plain_btn),
            ],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(8),
        });

        let t = platform_node(&ctx, NodeId(1));
        assert!(allowed(&t, sel!(accessibilityHeader)));
        assert!(allowed(&t, sel!(accessibilityColumnHeaderUIElements)));
        assert!(allowed(&t, sel!(accessibilityRowHeaderUIElements)));
        assert_eq!(node_id_of(&ax_header(&t).expect("AXHeader"), &ctx), NodeId(2));
        assert_eq!(
            row_ids(&ax_column_header_ui_elements(&t).unwrap(), &ctx),
            vec![NodeId(3), NodeId(4), NodeId(5)]
        );
        assert_eq!(
            row_ids(&ax_row_header_ui_elements(&t).unwrap(), &ctx),
            vec![NodeId(7), NodeId(11)]
        );

        let c11 = platform_node(&ctx, NodeId(8));
        assert!(allowed(&c11, sel!(accessibilityColumnHeaderUIElements)));
        assert!(allowed(&c11, sel!(accessibilityRowHeaderUIElements)));
        assert!(!allowed(&c11, sel!(accessibilityHeader)));
        assert_eq!(
            row_ids(&ax_column_header_ui_elements(&c11).unwrap(), &ctx),
            vec![NodeId(4)]
        );
        assert_eq!(
            row_ids(&ax_row_header_ui_elements(&c11).unwrap(), &ctx),
            vec![NodeId(7)]
        );

        let c22 = platform_node(&ctx, NodeId(13));
        assert_eq!(
            row_ids(&ax_column_header_ui_elements(&c22).unwrap(), &ctx),
            vec![NodeId(5)]
        );
        assert_eq!(
            row_ids(&ax_row_header_ui_elements(&c22).unwrap(), &ctx),
            vec![NodeId(11)]
        );

        // Header cells exclude themselves on their own axis while keeping cross-axis headers.
        let ch1 = platform_node(&ctx, NodeId(4));
        assert!(allowed(&ch1, sel!(accessibilityColumnHeaderUIElements)));
        assert!(allowed(&ch1, sel!(accessibilityRowHeaderUIElements)));
        assert!(!allowed(&ch1, sel!(accessibilityHeader)));
        assert_eq!(row_ids(&ax_column_header_ui_elements(&ch1).unwrap(), &ctx), vec![]);
        assert_eq!(row_ids(&ax_row_header_ui_elements(&ch1).unwrap(), &ctx), vec![]);

        let rh1 = platform_node(&ctx, NodeId(7));
        assert_eq!(
            row_ids(&ax_column_header_ui_elements(&rh1).unwrap(), &ctx),
            vec![NodeId(3)]
        );
        assert_eq!(row_ids(&ax_row_header_ui_elements(&rh1).unwrap(), &ctx), vec![]);

        // Headerless table does not advertise AXHeader.
        let ht = platform_node(&ctx, NodeId(20));
        assert!(!allowed(&ht, sel!(accessibilityHeader)));
        assert!(ax_header(&ht).is_none());
        assert_eq!(row_ids(&ax_column_header_ui_elements(&ht).unwrap(), &ctx), vec![]);
        let hlc = platform_node(&ctx, NodeId(22));
        assert!(allowed(&hlc, sel!(accessibilityColumnHeaderUIElements)));
        assert_eq!(row_ids(&ax_column_header_ui_elements(&hlc).unwrap(), &ctx), vec![]);

        // Non-table nodes, layout tables, rows, and orphan cells reject all header selectors.
        for id in [NodeId(2), NodeId(30), NodeId(32), NodeId(40), NodeId(41)] {
            let n = platform_node(&ctx, id);
            assert!(!allowed(&n, sel!(accessibilityColumnHeaderUIElements)));
            assert!(!allowed(&n, sel!(accessibilityRowHeaderUIElements)));
            assert!(!allowed(&n, sel!(accessibilityHeader)));
            assert!(ax_column_header_ui_elements(&n).is_none());
            assert!(ax_row_header_ui_elements(&n).is_none());
            assert!(ax_header(&n).is_none());
        }
    }

    #[test]
    fn merged_column_and_row_header_spans_resolve_cleanly() {
        let mut root = Node::new(Role::Window);
        root.set_children(vec![NodeId(1)]);

        let mut grid = Node::new(Role::Grid);
        grid.set_children(vec![NodeId(2), NodeId(10)]);

        let mut thead = Node::new(Role::RowGroup);
        thead.set_children(vec![NodeId(3), NodeId(7)]);

        let mut hdr0 = Node::new(Role::Row);
        hdr0.set_children(vec![NodeId(4), NodeId(5), NodeId(6)]);
        let mut col_region = Node::new(Role::ColumnHeader);
        col_region.set_row_span(2);
        let mut col_quarter = Node::new(Role::ColumnHeader);
        col_quarter.set_column_span(2);
        let mut col_notes = Node::new(Role::ColumnHeader);
        col_notes.set_row_span(2);

        let mut hdr1 = Node::new(Role::Row);
        hdr1.set_children(vec![NodeId(8), NodeId(9)]);
        let col_rev = Node::new(Role::ColumnHeader);
        let col_cost = Node::new(Role::ColumnHeader);

        let mut tbody = Node::new(Role::RowGroup);
        tbody.set_children(vec![NodeId(11), NodeId(16)]);

        let mut body0 = Node::new(Role::Row);
        body0.set_children(vec![NodeId(12), NodeId(13), NodeId(14), NodeId(15)]);
        let mut row_emea = Node::new(Role::RowHeader);
        row_emea.set_row_span(2);
        let c_2_1 = Node::new(Role::GridCell);
        let c_2_2 = Node::new(Role::GridCell);
        let c_2_3 = Node::new(Role::GridCell);

        let mut body1 = Node::new(Role::Row);
        body1.set_children(vec![NodeId(17), NodeId(18)]);
        let mut c_3_merged = Node::new(Role::GridCell);
        c_3_merged.set_column_span(2);
        let c_3_3 = Node::new(Role::GridCell);

        let (ctx, _) = make_context(TreeUpdate {
            nodes: vec![
                (NodeId(0), root),
                (NodeId(1), grid),
                (NodeId(2), thead),
                (NodeId(3), hdr0),
                (NodeId(4), col_region),
                (NodeId(5), col_quarter),
                (NodeId(6), col_notes),
                (NodeId(7), hdr1),
                (NodeId(8), col_rev),
                (NodeId(9), col_cost),
                (NodeId(10), tbody),
                (NodeId(11), body0),
                (NodeId(12), row_emea),
                (NodeId(13), c_2_1),
                (NodeId(14), c_2_2),
                (NodeId(15), c_2_3),
                (NodeId(16), body1),
                (NodeId(17), c_3_merged),
                (NodeId(18), c_3_3),
            ],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(13),
        });

        // Dedicated header RowGroup is exposed as AXHeader.
        let g = platform_node(&ctx, NodeId(1));
        assert!(allowed(&g, sel!(accessibilityHeader)));
        assert_eq!(node_id_of(&ax_header(&g).expect("AXHeader"), &ctx), NodeId(2));

        // Data cells under merged column header receive both super-header and sub-header.
        let n13 = platform_node(&ctx, NodeId(13));
        assert_eq!(
            row_ids(&ax_column_header_ui_elements(&n13).unwrap(), &ctx),
            vec![NodeId(5), NodeId(8)]
        );
        assert_eq!(
            row_ids(&ax_row_header_ui_elements(&n13).unwrap(), &ctx),
            vec![NodeId(12)]
        );

        let n14 = platform_node(&ctx, NodeId(14));
        assert_eq!(
            row_ids(&ax_column_header_ui_elements(&n14).unwrap(), &ctx),
            vec![NodeId(5), NodeId(9)]
        );
        assert_eq!(
            row_ids(&ax_row_header_ui_elements(&n14).unwrap(), &ctx),
            vec![NodeId(12)]
        );

        // Merged data cell in row 3 resolves spanned row header and every overlapping column header.
        let n17 = platform_node(&ctx, NodeId(17));
        assert_eq!(
            row_ids(&ax_column_header_ui_elements(&n17).unwrap(), &ctx),
            vec![NodeId(5), NodeId(8), NodeId(9)]
        );
        assert_eq!(
            row_ids(&ax_row_header_ui_elements(&n17).unwrap(), &ctx),
            vec![NodeId(12)]
        );

        let n18 = platform_node(&ctx, NodeId(18));
        assert_eq!(
            row_ids(&ax_column_header_ui_elements(&n18).unwrap(), &ctx),
            vec![NodeId(6)]
        );
        assert_eq!(
            row_ids(&ax_row_header_ui_elements(&n18).unwrap(), &ctx),
            vec![NodeId(12)]
        );

        // Sub-header points up to its ancestor super-header without creating a cycle back down.
        let rev = platform_node(&ctx, NodeId(8));
        assert_eq!(
            row_ids(&ax_column_header_ui_elements(&rev).unwrap(), &ctx),
            vec![NodeId(5)]
        );
        let quarter = platform_node(&ctx, NodeId(5));
        assert_eq!(row_ids(&ax_column_header_ui_elements(&quarter).unwrap(), &ctx), vec![]);

        // Row header resolves its column header and excludes itself from row headers.
        let emea = platform_node(&ctx, NodeId(12));
        assert_eq!(
            row_ids(&ax_column_header_ui_elements(&emea).unwrap(), &ctx),
            vec![NodeId(4)]
        );
        assert_eq!(row_ids(&ax_row_header_ui_elements(&emea).unwrap(), &ctx), vec![]);
    }

    #[test]
    fn treegrid_virtual_indices_and_nested_table_headers_stay_scoped() {
        let mut root = Node::new(Role::Window);
        root.set_children(vec![NodeId(1)]);

        let mut tg = Node::new(Role::TreeGrid);
        tg.set_children(vec![NodeId(2)]);

        // Mixed RowGroup containing both header and body rows must fall back to the header Row.
        let mut all_group = Node::new(Role::RowGroup);
        all_group.set_children(vec![NodeId(3), NodeId(6)]);

        let mut hdr_row = Node::new(Role::Row);
        hdr_row.set_row_index(0);
        hdr_row.set_children(vec![NodeId(4), NodeId(5)]);
        let mut tg_h0 = Node::new(Role::ColumnHeader);
        tg_h0.set_column_index(0);
        let mut tg_h1 = Node::new(Role::ColumnHeader);
        tg_h1.set_column_index(1);

        let mut body_row = Node::new(Role::Row);
        body_row.set_row_index(100);
        body_row.set_children(vec![NodeId(7), NodeId(8)]);
        let mut tg_rh = Node::new(Role::RowHeader);
        tg_rh.set_column_index(0);
        let mut tg_cell = Node::new(Role::GridCell);
        tg_cell.set_column_index(1);
        tg_cell.set_children(vec![NodeId(9)]);

        let mut inner_table = Node::new(Role::Table);
        inner_table.set_children(vec![NodeId(10), NodeId(12)]);
        let mut inner_hdr_row = Node::new(Role::Row);
        inner_hdr_row.set_children(vec![NodeId(11)]);
        let inner_ch = Node::new(Role::ColumnHeader);
        let mut inner_body_row = Node::new(Role::Row);
        inner_body_row.set_children(vec![NodeId(13)]);
        let inner_cell = Node::new(Role::Cell);

        let (ctx, _) = make_context(TreeUpdate {
            nodes: vec![
                (NodeId(0), root),
                (NodeId(1), tg),
                (NodeId(2), all_group),
                (NodeId(3), hdr_row),
                (NodeId(4), tg_h0),
                (NodeId(5), tg_h1),
                (NodeId(6), body_row),
                (NodeId(7), tg_rh),
                (NodeId(8), tg_cell),
                (NodeId(9), inner_table),
                (NodeId(10), inner_hdr_row),
                (NodeId(11), inner_ch),
                (NodeId(12), inner_body_row),
                (NodeId(13), inner_cell),
            ],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(8),
        });

        let outer = platform_node(&ctx, NodeId(1));
        assert_eq!(node_id_of(&ax_header(&outer).expect("AXHeader"), &ctx), NodeId(3));
        assert_eq!(
            row_ids(&ax_column_header_ui_elements(&outer).unwrap(), &ctx),
            vec![NodeId(4), NodeId(5)]
        );

        let outer_cell = platform_node(&ctx, NodeId(8));
        assert_eq!(
            row_ids(&ax_column_header_ui_elements(&outer_cell).unwrap(), &ctx),
            vec![NodeId(5)]
        );
        assert_eq!(
            row_ids(&ax_row_header_ui_elements(&outer_cell).unwrap(), &ctx),
            vec![NodeId(7)]
        );

        let inner = platform_node(&ctx, NodeId(9));
        assert_eq!(node_id_of(&ax_header(&inner).expect("inner AXHeader"), &ctx), NodeId(10));
        let inner_c = platform_node(&ctx, NodeId(13));
        assert_eq!(
            row_ids(&ax_column_header_ui_elements(&inner_c).unwrap(), &ctx),
            vec![NodeId(11)]
        );
        assert_eq!(row_ids(&ax_row_header_ui_elements(&inner_c).unwrap(), &ctx), vec![]);
    }

    fn ax_role(node: &PlatformNode) -> String {
        let role: Retained<NSAccessibilityRole> = unsafe { msg_send![node, accessibilityRole] };
        role.to_string()
    }

    fn ax_subrole(node: &PlatformNode) -> Option<String> {
        let subrole: Option<Retained<NSAccessibilitySubrole>> =
            unsafe { msg_send![node, accessibilitySubrole] };
        subrole.map(|s| s.to_string())
    }

    fn ax_role_description(node: &PlatformNode) -> Option<String> {
        let desc: Option<Retained<NSString>> =
            unsafe { msg_send![node, accessibilityRoleDescription] };
        desc.map(|s| s.to_string())
    }

    fn ax_title(node: &PlatformNode) -> Option<String> {
        let title: Option<Retained<NSString>> = unsafe { msg_send![node, accessibilityTitle] };
        title.map(|s| s.to_string())
    }

    #[test]
    fn feed_exposes_group_role_application_group_subrole_and_feed_role_description() {
        let mut root = Node::new(Role::Window);
        root.set_children(vec![NodeId(1), NodeId(3), NodeId(4)]);

        let mut feed = Node::new(Role::Feed);
        feed.set_label("Posts");
        feed.set_children(vec![NodeId(2)]);

        let mut article = Node::new(Role::Article);
        article.set_label("Post 0");

        let mut custom_feed = Node::new(Role::Feed);
        custom_feed.set_label("Updates");
        custom_feed.set_role_description("news stream");

        let mut group = Node::new(Role::Group);
        group.set_label("Plain group");

        let (ctx, _) = make_context(TreeUpdate {
            nodes: vec![
                (NodeId(0), root),
                (NodeId(1), feed),
                (NodeId(2), article),
                (NodeId(3), custom_feed),
                (NodeId(4), group),
            ],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
        });

        let feed_node = platform_node(&ctx, NodeId(1));
        assert!(allowed(&feed_node, sel!(accessibilityRole)));
        assert!(allowed(&feed_node, sel!(accessibilitySubrole)));
        assert!(allowed(&feed_node, sel!(accessibilityRoleDescription)));
        assert_eq!(ax_role(&feed_node), unsafe { NSAccessibilityGroupRole }.to_string());
        assert_eq!(ax_subrole(&feed_node).as_deref(), Some("AXApplicationGroup"));
        assert_eq!(ax_role_description(&feed_node).as_deref(), Some("feed"));
        assert_eq!(ax_title(&feed_node).as_deref(), Some("Posts"));

        let custom_node = platform_node(&ctx, NodeId(3));
        assert_eq!(ax_role(&custom_node), unsafe { NSAccessibilityGroupRole }.to_string());
        assert_eq!(ax_subrole(&custom_node).as_deref(), Some("AXApplicationGroup"));
        assert_eq!(ax_role_description(&custom_node).as_deref(), Some("news stream"));

        let group_node = platform_node(&ctx, NodeId(4));
        assert_eq!(ax_role(&group_node), unsafe { NSAccessibilityGroupRole }.to_string());
        assert_eq!(ax_subrole(&group_node).as_deref(), Some("AXApplicationGroup"));
        assert_ne!(ax_role_description(&group_node).as_deref(), Some("feed"));
    }

    fn ax_action_names(node: &PlatformNode) -> Vec<String> {
        let names: Retained<NSArray<NSString>> =
            unsafe { msg_send![node, accessibilityActionNames] };
        (0..names.len())
            .map(|i| names.objectAtIndex(i).to_string())
            .collect()
    }

    fn perform_ax_action(node: &PlatformNode, action: &NSString) {
        unsafe {
            let () = msg_send![node, accessibilityPerformAction: action];
        }
    }

    #[test]
    fn scroll_area_exposes_and_performs_ax_scroll_by_page_actions() {
        let mut root = Node::new(Role::Window);
        root.set_children(vec![
            NodeId(1),
            NodeId(2),
            NodeId(3),
            NodeId(4),
            NodeId(5),
            NodeId(6),
        ]);

        // Vertical-only scroll viewport.
        let mut pane = Node::new(Role::ScrollView);
        pane.set_scroll_y(0.0);
        pane.set_scroll_y_min(0.0);
        pane.set_scroll_y_max(400.0);
        pane.add_action(Action::ScrollUp);
        pane.add_action(Action::ScrollDown);
        pane.add_action(Action::SetScrollOffset);

        // Horizontal-only scroll viewport (scroll_y range 0..=0 mirrors Rune's scroll_x()).
        let mut strip = Node::new(Role::ScrollView);
        strip.set_scroll_y(0.0);
        strip.set_scroll_y_min(0.0);
        strip.set_scroll_y_max(0.0);
        strip.set_scroll_x(0.0);
        strip.set_scroll_x_min(0.0);
        strip.set_scroll_x_max(600.0);
        strip.add_action(Action::ScrollUp);
        strip.add_action(Action::ScrollDown);
        strip.add_action(Action::ScrollLeft);
        strip.add_action(Action::ScrollRight);
        strip.add_action(Action::SetScrollOffset);

        // Two-axis scroll viewport that also supports ScrollIntoView.
        let mut board = Node::new(Role::ScrollView);
        board.set_scroll_y(20.0);
        board.set_scroll_y_min(0.0);
        board.set_scroll_y_max(400.0);
        board.set_scroll_x(10.0);
        board.set_scroll_x_min(0.0);
        board.set_scroll_x_max(600.0);
        board.add_action(Action::ScrollIntoView);
        board.add_action(Action::ScrollUp);
        board.add_action(Action::ScrollDown);
        board.add_action(Action::ScrollLeft);
        board.add_action(Action::ScrollRight);

        // Unbounded scroll node (scroll action without explicit min/max).
        let mut unbounded = Node::new(Role::ScrollView);
        unbounded.add_action(Action::ScrollDown);

        // Disabled scroll viewport and non-scrollable button.
        let mut disabled = Node::new(Role::ScrollView);
        disabled.set_disabled();
        disabled.set_scroll_y(0.0);
        disabled.set_scroll_y_min(0.0);
        disabled.set_scroll_y_max(400.0);
        disabled.add_action(Action::ScrollDown);

        let button = Node::new(Role::Button);

        let (ctx, actions) = make_context(TreeUpdate {
            nodes: vec![
                (NodeId(0), root),
                (NodeId(1), pane),
                (NodeId(2), strip),
                (NodeId(3), board),
                (NodeId(4), unbounded),
                (NodeId(5), disabled),
                (NodeId(6), button),
            ],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
        });

        let pane_el = platform_node(&ctx, NodeId(1));
        assert_eq!(
            ax_action_names(&pane_el),
            vec![SCROLL_UP_BY_PAGE_ACTION, SCROLL_DOWN_BY_PAGE_ACTION]
        );
        perform_ax_action(&pane_el, ns_string!(SCROLL_DOWN_BY_PAGE_ACTION));
        perform_ax_action(&pane_el, ns_string!(SCROLL_UP_BY_PAGE_ACTION));
        perform_ax_action(&pane_el, ns_string!(SCROLL_LEFT_BY_PAGE_ACTION));
        perform_ax_action(&pane_el, ns_string!(SCROLL_RIGHT_BY_PAGE_ACTION));

        let strip_el = platform_node(&ctx, NodeId(2));
        assert_eq!(
            ax_action_names(&strip_el),
            vec![SCROLL_LEFT_BY_PAGE_ACTION, SCROLL_RIGHT_BY_PAGE_ACTION]
        );
        perform_ax_action(&strip_el, ns_string!(SCROLL_RIGHT_BY_PAGE_ACTION));
        perform_ax_action(&strip_el, ns_string!(SCROLL_LEFT_BY_PAGE_ACTION));
        perform_ax_action(&strip_el, ns_string!(SCROLL_DOWN_BY_PAGE_ACTION));

        let board_el = platform_node(&ctx, NodeId(3));
        assert_eq!(
            ax_action_names(&board_el),
            vec![
                SCROLL_TO_VISIBLE_ACTION,
                SCROLL_UP_BY_PAGE_ACTION,
                SCROLL_DOWN_BY_PAGE_ACTION,
                SCROLL_LEFT_BY_PAGE_ACTION,
                SCROLL_RIGHT_BY_PAGE_ACTION,
            ]
        );
        perform_ax_action(&board_el, ns_string!(SCROLL_TO_VISIBLE_ACTION));
        perform_ax_action(&board_el, ns_string!(SCROLL_DOWN_BY_PAGE_ACTION));
        perform_ax_action(&board_el, ns_string!(SCROLL_RIGHT_BY_PAGE_ACTION));

        let unbounded_el = platform_node(&ctx, NodeId(4));
        assert_eq!(ax_action_names(&unbounded_el), vec![SCROLL_DOWN_BY_PAGE_ACTION]);
        perform_ax_action(&unbounded_el, ns_string!(SCROLL_DOWN_BY_PAGE_ACTION));

        let disabled_el = platform_node(&ctx, NodeId(5));
        assert!(ax_action_names(&disabled_el).is_empty());
        perform_ax_action(&disabled_el, ns_string!(SCROLL_DOWN_BY_PAGE_ACTION));

        let button_el = platform_node(&ctx, NodeId(6));
        assert!(ax_action_names(&button_el).is_empty());
        perform_ax_action(&button_el, ns_string!(SCROLL_DOWN_BY_PAGE_ACTION));

        let page = Some(ActionData::ScrollUnit(ScrollUnit::Page));
        assert_eq!(
            *actions.borrow(),
            vec![
                ActionRequest {
                    action: Action::ScrollDown,
                    target_tree: TreeId::ROOT,
                    target_node: NodeId(1),
                    data: page.clone(),
                },
                ActionRequest {
                    action: Action::ScrollUp,
                    target_tree: TreeId::ROOT,
                    target_node: NodeId(1),
                    data: page.clone(),
                },
                ActionRequest {
                    action: Action::ScrollRight,
                    target_tree: TreeId::ROOT,
                    target_node: NodeId(2),
                    data: page.clone(),
                },
                ActionRequest {
                    action: Action::ScrollLeft,
                    target_tree: TreeId::ROOT,
                    target_node: NodeId(2),
                    data: page.clone(),
                },
                ActionRequest {
                    action: Action::ScrollIntoView,
                    target_tree: TreeId::ROOT,
                    target_node: NodeId(3),
                    data: None,
                },
                ActionRequest {
                    action: Action::ScrollDown,
                    target_tree: TreeId::ROOT,
                    target_node: NodeId(3),
                    data: page.clone(),
                },
                ActionRequest {
                    action: Action::ScrollRight,
                    target_tree: TreeId::ROOT,
                    target_node: NodeId(3),
                    data: page.clone(),
                },
                ActionRequest {
                    action: Action::ScrollDown,
                    target_tree: TreeId::ROOT,
                    target_node: NodeId(4),
                    data: page,
                },
            ]
        );
    }

    #[test]
    fn scroll_page_actions_reject_single_non_finite_bound() {
        assert!(!axis_can_scroll(Some(f64::NAN), None));
        assert!(!axis_can_scroll(None, Some(f64::NAN)));
        assert!(!axis_can_scroll(Some(f64::INFINITY), None));
        assert!(!axis_can_scroll(None, Some(f64::NEG_INFINITY)));
        assert!(!axis_can_scroll(Some(0.0), Some(f64::NAN)));
        assert!(!axis_can_scroll(Some(f64::NAN), Some(100.0)));
        assert!(!axis_can_scroll(Some(0.0), Some(0.0)));
        assert!(!axis_can_scroll(Some(5.0), Some(4.0)));
        assert!(axis_can_scroll(Some(0.0), None));
        assert!(axis_can_scroll(None, Some(100.0)));
        assert!(axis_can_scroll(None, None));
        assert!(axis_can_scroll(Some(0.0), Some(100.0)));

        let mut root = Node::new(Role::Window);
        root.set_children(vec![NodeId(1), NodeId(2), NodeId(3)]);

        // Only scroll_y_min supplied as NaN (no max): must not expose or perform scroll actions.
        let mut nan_y_min = Node::new(Role::ScrollView);
        nan_y_min.set_scroll_y_min(f64::NAN);
        nan_y_min.add_action(Action::ScrollUp);
        nan_y_min.add_action(Action::ScrollDown);

        // Only scroll_x_max supplied as +inf (no min): must not expose or perform scroll actions.
        let mut inf_x_max = Node::new(Role::ScrollView);
        inf_x_max.set_scroll_x_max(f64::INFINITY);
        inf_x_max.add_action(Action::ScrollLeft);
        inf_x_max.add_action(Action::ScrollRight);

        // Single finite bound remains scrollable.
        let mut finite_min_only = Node::new(Role::ScrollView);
        finite_min_only.set_scroll_y_min(0.0);
        finite_min_only.add_action(Action::ScrollDown);

        let (ctx, actions) = make_context(TreeUpdate {
            nodes: vec![
                (NodeId(0), root),
                (NodeId(1), nan_y_min),
                (NodeId(2), inf_x_max),
                (NodeId(3), finite_min_only),
            ],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
        });

        let nan_el = platform_node(&ctx, NodeId(1));
        assert!(ax_action_names(&nan_el).is_empty());
        perform_ax_action(&nan_el, ns_string!(SCROLL_DOWN_BY_PAGE_ACTION));

        let inf_el = platform_node(&ctx, NodeId(2));
        assert!(ax_action_names(&inf_el).is_empty());
        perform_ax_action(&inf_el, ns_string!(SCROLL_RIGHT_BY_PAGE_ACTION));

        let ok_el = platform_node(&ctx, NodeId(3));
        assert_eq!(ax_action_names(&ok_el), vec![SCROLL_DOWN_BY_PAGE_ACTION]);
        perform_ax_action(&ok_el, ns_string!(SCROLL_DOWN_BY_PAGE_ACTION));

        assert_eq!(
            *actions.borrow(),
            vec![ActionRequest {
                action: Action::ScrollDown,
                target_tree: TreeId::ROOT,
                target_node: NodeId(3),
                data: Some(ActionData::ScrollUnit(ScrollUnit::Page)),
            }]
        );
    }

    fn ax_attributed_string_for_range(
        node: &PlatformNode,
        range: NSRange,
    ) -> Option<Retained<NSAttributedString>> {
        unsafe { msg_send![node, accessibilityAttributedStringForRange: range] }
    }

    fn ax_style_range_for_index(node: &PlatformNode, index: NSInteger) -> NSRange {
        unsafe { msg_send![node, accessibilityStyleRangeForIndex: index] }
    }

    fn ax_range_for_line(node: &PlatformNode, line: NSInteger) -> NSRange {
        unsafe { msg_send![node, accessibilityRangeForLine: line] }
    }

    fn ax_line_for_index(node: &PlatformNode, index: NSInteger) -> NSInteger {
        unsafe { msg_send![node, accessibilityLineForIndex: index] }
    }

    fn attr_bool_at(
        attr_str: &NSAttributedString,
        key: &NSString,
        index: usize,
    ) -> (Option<bool>, NSRange) {
        let mut eff = NSRange::new(0, 0);
        let val: Option<Retained<AnyObject>> = unsafe {
            msg_send![
                attr_str,
                attribute: key,
                atIndex: index,
                effectiveRange: &mut eff as *mut NSRange
            ]
        };
        let flag = val.map(|obj| {
            let is_number: Bool = unsafe { msg_send![&*obj, isKindOfClass: NSNumber::class()] };
            assert!(is_number.as_bool(), "expected NSNumber attribute");
            let number = unsafe { &*(&*obj as *const AnyObject).cast::<NSNumber>() };
            number.as_bool()
        });
        (flag, eff)
    }

    #[test]
    fn long_and_elided_fields_expose_spelling_attributes_and_preserve_visual_lines() {
        use accesskit::TextPosition;

        let mut root = Node::new(Role::Window);
        root.set_children(vec![NodeId(1), NodeId(20)]);

        // Windowed long field whose first visual line is split around misspelled "wrnog".
        let long_val = "Hello wrnog world\nnext line";
        let mut long_field = Node::new(Role::MultilineTextInput);
        long_field.set_value(long_val);
        long_field.set_text_selection(TextSelection {
            anchor: TextPosition { node: NodeId(1), character_index: 6 },
            focus: TextPosition { node: NodeId(1), character_index: 11 },
        });
        long_field.set_children(vec![NodeId(2)]);

        let mut long_box = Node::new(Role::GenericContainer);
        long_box.set_class_name("\x1frune-lines");
        long_box.set_author_id("1234:0");
        long_box.set_children(vec![NodeId(3), NodeId(4), NodeId(5), NodeId(6)]);

        let mut seg0 = Node::new(Role::GenericContainer);
        seg0.set_class_name("\x1frune-line");
        seg0.set_author_id("0:6");
        seg0.set_next_on_line(NodeId(4));

        let mut seg1 = Node::new(Role::GenericContainer);
        seg1.set_class_name("\x1frune-line");
        seg1.set_author_id("6:11");
        seg1.set_previous_on_line(NodeId(3));
        seg1.set_next_on_line(NodeId(5));
        seg1.set_is_spelling_error();

        let mut seg2 = Node::new(Role::GenericContainer);
        seg2.set_class_name("\x1frune-line");
        seg2.set_author_id("11:18");
        seg2.set_previous_on_line(NodeId(4));

        let mut seg3 = Node::new(Role::GenericContainer);
        seg3.set_class_name("\x1frune-line");
        seg3.set_author_id("18:27");

        // Elided field: visible "wrnog" is marked; hidden "anotherr" past ellipsis stays clean.
        let elided_val = "wrnog visible extra filler before anotherr hidden";
        let mut elided_field = Node::new(Role::TextInput);
        elided_field.set_value(elided_val);
        elided_field.set_text_selection(TextSelection {
            anchor: TextPosition { node: NodeId(20), character_index: 0 },
            focus: TextPosition { node: NodeId(20), character_index: 0 },
        });
        elided_field.set_children(vec![NodeId(21)]);

        let mut elided_box = Node::new(Role::GenericContainer);
        elided_box.set_class_name("\x1frune-lines");
        elided_box.set_author_id("5678:0");
        elided_box.set_children(vec![NodeId(22), NodeId(23)]);

        let mut eseg0 = Node::new(Role::GenericContainer);
        eseg0.set_class_name("\x1frune-line");
        eseg0.set_author_id("0:5");
        eseg0.set_next_on_line(NodeId(23));
        eseg0.set_is_spelling_error();

        let mut eseg1 = Node::new(Role::GenericContainer);
        eseg1.set_class_name("\x1frune-line");
        eseg1.set_author_id("5:49");
        eseg1.set_previous_on_line(NodeId(22));

        let (ctx, _) = make_context(TreeUpdate {
            nodes: vec![
                (NodeId(0), root),
                (NodeId(1), long_field),
                (NodeId(2), long_box),
                (NodeId(3), seg0),
                (NodeId(4), seg1),
                (NodeId(5), seg2),
                (NodeId(6), seg3),
                (NodeId(20), elided_field),
                (NodeId(21), elided_box),
                (NodeId(22), eseg0),
                (NodeId(23), eseg1),
            ],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(1),
        });

        let marked_key = unsafe { NSAccessibilityMarkedMisspelledTextAttribute };
        let misspelled_key = unsafe { NSAccessibilityMisspelledTextAttribute };

        let lf = platform_node(&ctx, NodeId(1));
        let attr = ax_attributed_string_for_range(&lf, NSRange::new(0, 18))
            .expect("long-field attributed string");
        let plain: Retained<NSString> = unsafe { msg_send![&*attr, string] };
        assert_eq!(plain.to_string(), "Hello wrnog world\n");

        let (m0, r0) = attr_bool_at(&attr, marked_key, 0);
        assert_eq!((m0, r0.location, r0.length), (None, 0, 6));
        let (m1, r1) = attr_bool_at(&attr, marked_key, 6);
        assert_eq!((m1, r1.location, r1.length), (Some(true), 6, 5));
        let (s1, sr1) = attr_bool_at(&attr, misspelled_key, 6);
        assert_eq!((s1, sr1.location, sr1.length), (Some(true), 6, 5));
        let (m2, r2) = attr_bool_at(&attr, marked_key, 11);
        assert_eq!((m2, r2.location, r2.length), (None, 11, 7));

        let style_clean = ax_style_range_for_index(&lf, 2);
        assert_eq!((style_clean.location, style_clean.length), (0, 6));
        let style_err = ax_style_range_for_index(&lf, 7);
        assert_eq!((style_err.location, style_err.length), (6, 5));
        let style_tail = ax_style_range_for_index(&lf, 14);
        assert_eq!((style_tail.location, style_tail.length), (11, 16));

        // Visual-line queries stay unified across spelling-split segments.
        let line0 = ax_range_for_line(&lf, 0);
        assert_eq!((line0.location, line0.length), (0, 18));
        let line1 = ax_range_for_line(&lf, 1);
        assert_eq!((line1.location, line1.length), (18, 9));
        assert_eq!(ax_line_for_index(&lf, 14), 0);
        assert_eq!(ax_line_for_index(&lf, 20), 1);

        let ef = platform_node(&ctx, NodeId(20));
        let eattr = ax_attributed_string_for_range(&ef, NSRange::new(0, elided_val.len()))
            .expect("elided-field attributed string");
        let (em0, er0) = attr_bool_at(&eattr, marked_key, 0);
        assert_eq!((em0, er0.location, er0.length), (Some(true), 0, 5));
        let (es0, _) = attr_bool_at(&eattr, misspelled_key, 0);
        assert_eq!(es0, Some(true));
        let (em1, er1) = attr_bool_at(&eattr, marked_key, 34);
        assert_eq!((em1, er1.location, er1.length), (None, 5, 44));
    }
}
