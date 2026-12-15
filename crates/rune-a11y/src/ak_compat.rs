//! Temporary `M4-1..M4-3` compatibility bridge between `rune-a11y` and upstream `accesskit` 0.25
//! for platforms whose native adapters are not yet promoted (Windows, Linux, Android).

#![forbid(unsafe_code)]

pub use accesskit as upstream;

use crate::{
    Action, ActionData, ActionHandler, ActionRequest, ActivationHandler, Affine, AriaCurrent,
    AutoComplete, Color, CustomAction, DeactivationHandler, HasPopup, Invalid, ListStyle, Live,
    Node, NodeId, Orientation, Point, Rect, Role, ScrollHint, ScrollUnit, SortDirection,
    TextAlign, TextDecoration, TextDecorationStyle, TextDirection, TextPosition, TextSelection,
    Toggled, TreeId, TreeInfo, TreeUpdate, VerticalOffset,
};

#[inline]
pub fn to_ak_node_id(id: NodeId) -> accesskit::NodeId {
    accesskit::NodeId(id.0)
}

#[inline]
pub fn from_ak_node_id(id: accesskit::NodeId) -> NodeId {
    NodeId(id.0)
}

#[inline]
pub fn to_ak_tree_id(id: TreeId) -> accesskit::TreeId {
    if id == TreeId::ROOT {
        accesskit::TreeId::ROOT
    } else {
        accesskit::TreeId(accesskit::Uuid::from_u128(u128::from(id.0)))
    }
}

#[inline]
pub fn from_ak_tree_id(id: accesskit::TreeId) -> TreeId {
    if id == accesskit::TreeId::ROOT {
        TreeId::ROOT
    } else {
        TreeId(id.0.as_u128() as u32)
    }
}

#[inline]
pub fn to_ak_point(p: Point) -> accesskit::Point {
    accesskit::Point::new(p.x, p.y)
}

#[inline]
pub fn from_ak_point(p: accesskit::Point) -> Point {
    Point::new(p.x, p.y)
}

#[inline]
pub fn to_ak_rect(r: Rect) -> accesskit::Rect {
    accesskit::Rect::new(r.x0, r.y0, r.x1, r.y1)
}

#[inline]
pub fn to_ak_affine(a: Affine) -> accesskit::Affine {
    accesskit::Affine::new(a.as_coeffs())
}

#[inline]
fn to_ak_color(c: Color) -> accesskit::Color {
    accesskit::Color {
        red: c.red,
        green: c.green,
        blue: c.blue,
        alpha: c.alpha,
    }
}

#[inline]
fn to_ak_decoration(d: TextDecoration) -> accesskit::TextDecoration {
    accesskit::TextDecoration {
        style: match d.style {
            TextDecorationStyle::Solid => accesskit::TextDecorationStyle::Solid,
            TextDecorationStyle::Dotted => accesskit::TextDecorationStyle::Dotted,
            TextDecorationStyle::Dashed => accesskit::TextDecorationStyle::Dashed,
            TextDecorationStyle::Double => accesskit::TextDecorationStyle::Double,
            TextDecorationStyle::Wavy => accesskit::TextDecorationStyle::Wavy,
        },
        color: to_ak_color(d.color),
    }
}

#[inline]
fn to_ak_text_selection(s: TextSelection) -> accesskit::TextSelection {
    accesskit::TextSelection {
        anchor: accesskit::TextPosition {
            node: to_ak_node_id(s.anchor.node),
            character_index: s.anchor.character_index,
        },
        focus: accesskit::TextPosition {
            node: to_ak_node_id(s.focus.node),
            character_index: s.focus.character_index,
        },
    }
}

#[inline]
fn from_ak_text_selection(s: accesskit::TextSelection) -> TextSelection {
    TextSelection {
        anchor: TextPosition {
            node: from_ak_node_id(s.anchor.node),
            character_index: s.anchor.character_index,
        },
        focus: TextPosition {
            node: from_ak_node_id(s.focus.node),
            character_index: s.focus.character_index,
        },
    }
}

pub fn from_ak_action(a: accesskit::Action) -> Action {
    match a {
        accesskit::Action::Click => Action::Click,
        accesskit::Action::Focus => Action::Focus,
        accesskit::Action::Blur => Action::Blur,
        accesskit::Action::Collapse => Action::Collapse,
        accesskit::Action::Expand => Action::Expand,
        accesskit::Action::CustomAction => Action::CustomAction,
        accesskit::Action::Decrement => Action::Decrement,
        accesskit::Action::Increment => Action::Increment,
        accesskit::Action::HideTooltip => Action::HideTooltip,
        accesskit::Action::ShowTooltip => Action::ShowTooltip,
        accesskit::Action::ReplaceSelectedText => Action::ReplaceSelectedText,
        accesskit::Action::ScrollDown => Action::ScrollDown,
        accesskit::Action::ScrollLeft => Action::ScrollLeft,
        accesskit::Action::ScrollRight => Action::ScrollRight,
        accesskit::Action::ScrollUp => Action::ScrollUp,
        accesskit::Action::ScrollIntoView => Action::ScrollIntoView,
        accesskit::Action::ScrollToPoint => Action::ScrollToPoint,
        accesskit::Action::SetScrollOffset => Action::SetScrollOffset,
        accesskit::Action::SetTextSelection => Action::SetTextSelection,
        accesskit::Action::SetSequentialFocusNavigationStartingPoint => {
            Action::SetSequentialFocusNavigationStartingPoint
        }
        accesskit::Action::SetValue => Action::SetValue,
        accesskit::Action::ShowContextMenu => Action::ShowContextMenu,
    }
}

pub fn from_ak_action_data(d: accesskit::ActionData) -> ActionData {
    match d {
        accesskit::ActionData::CustomAction(id) => ActionData::CustomAction(id),
        accesskit::ActionData::Value(v) => ActionData::Value(v),
        accesskit::ActionData::NumericValue(v) => ActionData::NumericValue(v),
        accesskit::ActionData::ScrollUnit(u) => ActionData::ScrollUnit(match u {
            accesskit::ScrollUnit::Item => ScrollUnit::Item,
            accesskit::ScrollUnit::Page => ScrollUnit::Page,
        }),
        accesskit::ActionData::ScrollHint(h) => ActionData::ScrollHint(match h {
            accesskit::ScrollHint::TopLeft => ScrollHint::TopLeft,
            accesskit::ScrollHint::BottomRight => ScrollHint::BottomRight,
            accesskit::ScrollHint::TopEdge => ScrollHint::TopEdge,
            accesskit::ScrollHint::BottomEdge => ScrollHint::BottomEdge,
            accesskit::ScrollHint::LeftEdge => ScrollHint::LeftEdge,
            accesskit::ScrollHint::RightEdge => ScrollHint::RightEdge,
        }),
        accesskit::ActionData::ScrollToPoint(p) => ActionData::ScrollToPoint(from_ak_point(p)),
        accesskit::ActionData::SetScrollOffset(p) => ActionData::SetScrollOffset(from_ak_point(p)),
        accesskit::ActionData::SetTextSelection(s) => {
            ActionData::SetTextSelection(from_ak_text_selection(s))
        }
    }
}

pub fn from_ak_action_request(req: accesskit::ActionRequest) -> ActionRequest {
    ActionRequest {
        action: from_ak_action(req.action),
        target_tree: from_ak_tree_id(req.target_tree),
        target_node: from_ak_node_id(req.target_node),
        data: req.data.map(from_ak_action_data),
    }
}

const ACTION_MAP: [(Action, accesskit::Action); 22] = [
    (Action::Click, accesskit::Action::Click),
    (Action::Focus, accesskit::Action::Focus),
    (Action::Blur, accesskit::Action::Blur),
    (Action::Collapse, accesskit::Action::Collapse),
    (Action::Expand, accesskit::Action::Expand),
    (Action::CustomAction, accesskit::Action::CustomAction),
    (Action::Decrement, accesskit::Action::Decrement),
    (Action::Increment, accesskit::Action::Increment),
    (Action::HideTooltip, accesskit::Action::HideTooltip),
    (Action::ShowTooltip, accesskit::Action::ShowTooltip),
    (Action::ReplaceSelectedText, accesskit::Action::ReplaceSelectedText),
    (Action::ScrollDown, accesskit::Action::ScrollDown),
    (Action::ScrollLeft, accesskit::Action::ScrollLeft),
    (Action::ScrollRight, accesskit::Action::ScrollRight),
    (Action::ScrollUp, accesskit::Action::ScrollUp),
    (Action::ScrollIntoView, accesskit::Action::ScrollIntoView),
    (Action::ScrollToPoint, accesskit::Action::ScrollToPoint),
    (Action::SetScrollOffset, accesskit::Action::SetScrollOffset),
    (Action::SetTextSelection, accesskit::Action::SetTextSelection),
    (
        Action::SetSequentialFocusNavigationStartingPoint,
        accesskit::Action::SetSequentialFocusNavigationStartingPoint,
    ),
    (Action::SetValue, accesskit::Action::SetValue),
    (Action::ShowContextMenu, accesskit::Action::ShowContextMenu),
];

macro_rules! map_role {
    ($role:expr, [$($v:ident),* $(,)?]) => {
        match $role {
            $(Role::$v => accesskit::Role::$v,)*
        }
    };
}

pub fn to_ak_role(role: Role) -> accesskit::Role {
    map_role!(role, [
        Unknown, TextRun, Cell, Label, Image, Link, Row, ListItem, ListMarker, TreeItem,
        ListBoxOption, MenuItem, MenuListOption, Paragraph, GenericContainer, CheckBox,
        RadioButton, TextInput, Button, DefaultButton, Pane, RowHeader, ColumnHeader, RowGroup,
        List, Table, LayoutTableCell, LayoutTableRow, LayoutTable, Switch, Menu,
        MultilineTextInput, SearchInput, DateInput, DateTimeInput, WeekInput, MonthInput,
        TimeInput, EmailInput, NumberInput, PasswordInput, PhoneNumberInput, UrlInput, Abbr,
        Alert, AlertDialog, Application, Article, Audio, Banner, Blockquote, Canvas, Caption,
        Caret, Code, ColorWell, ComboBox, EditableComboBox, Complementary, Comment,
        ContentDeletion, ContentInsertion, ContentInfo, Definition, DescriptionList, Details,
        Dialog, DisclosureTriangle, Document, EmbeddedObject, Emphasis, Feed, FigureCaption,
        Figure, Footer, Form, Grid, GridCell, Group, Header, Heading, Iframe,
        IframePresentational, ImeCandidate, Keyboard, Legend, LineBreak, ListBox, Log, Main, Mark,
        Marquee, Math, MenuBar, MenuItemCheckBox, MenuItemRadio, MenuListPopup, Meter, Navigation,
        Note, PluginObject, ProgressIndicator, RadioGroup, Region, RootWebArea, Ruby,
        RubyAnnotation, ScrollBar, ScrollView, Search, Section, SectionFooter, SectionHeader,
        Slider, SpinButton, Splitter, Status, Strong, Suggestion, SvgRoot, Tab, TabList, TabPanel,
        Term, Time, Timer, TitleBar, Toolbar, Tooltip, Tree, TreeGrid, Video, WebView, Window,
        PdfActionableHighlight, PdfRoot, GraphicsDocument, GraphicsObject, GraphicsSymbol,
        DocAbstract, DocAcknowledgements, DocAfterword, DocAppendix, DocBackLink, DocBiblioEntry,
        DocBibliography, DocBiblioRef, DocChapter, DocColophon, DocConclusion, DocCover,
        DocCredit, DocCredits, DocDedication, DocEndnote, DocEndnotes, DocEpigraph, DocEpilogue,
        DocErrata, DocExample, DocFootnote, DocForeword, DocGlossary, DocGlossRef, DocIndex,
        DocIntroduction, DocNoteRef, DocNotice, DocPageBreak, DocPageFooter, DocPageHeader,
        DocPageList, DocPart, DocPreface, DocPrologue, DocPullquote, DocQna, DocSubtitle, DocTip,
        DocToc, ListGrid, Terminal,
    ])
}

pub fn to_ak_node(node: &Node) -> accesskit::Node {
    let mut out = accesskit::Node::new(to_ak_role(node.role()));
    if node.action_mask().0 != 0 || node.child_action_mask().0 != 0 {
        for &(r_act, ak_act) in &ACTION_MAP {
            if node.supports_action(r_act) {
                out.add_action(ak_act);
            }
            if node.child_supports_action(r_act) {
                out.add_child_action(ak_act);
            }
        }
    }
    if node.is_hidden() { out.set_hidden(); }
    if node.is_multiselectable() { out.set_multiselectable(); }
    if node.is_required() { out.set_required(); }
    if node.is_visited() { out.set_visited(); }
    if node.is_busy() { out.set_busy(); }
    if node.is_live_atomic() { out.set_live_atomic(); }
    if node.is_modal() { out.set_modal(); }
    if node.is_touch_transparent() { out.set_touch_transparent(); }
    if node.is_read_only() { out.set_read_only(); }
    if node.is_disabled() { out.set_disabled(); }
    if node.is_italic() { out.set_italic(); }
    if node.clips_children() { out.set_clips_children(); }
    if node.is_line_breaking_object() { out.set_is_line_breaking_object(); }
    if node.is_page_breaking_object() { out.set_is_page_breaking_object(); }
    if node.is_spelling_error() { out.set_is_spelling_error(); }
    if node.is_grammar_error() { out.set_is_grammar_error(); }
    if node.is_search_match() { out.set_is_search_match(); }
    if node.is_suggestion() { out.set_is_suggestion(); }
    if let Some(v) = node.is_expanded() { out.set_expanded(v); }
    if let Some(v) = node.is_selected() { out.set_selected(v); }
    if !node.children().is_empty() {
        out.set_children(node.children().iter().copied().map(to_ak_node_id).collect::<Vec<_>>());
    }
    if let Some(v) = node.label() { out.set_label(v); }
    if let Some(v) = node.value() { out.set_value(v); }
    if let Some(b) = node.bounds() { out.set_bounds(to_ak_rect(b)); }
    if node.text_run_ref().is_some() {
        if !node.character_lengths().is_empty() {
            out.set_character_lengths(node.character_lengths().to_vec());
        }
        if !node.word_starts().is_empty() {
            out.set_word_starts(node.word_starts().to_vec());
        }
        if let Some(v) = node.character_positions() { out.set_character_positions(v.to_vec()); }
        if let Some(v) = node.character_widths() { out.set_character_widths(v.to_vec()); }
        if let Some(id) = node.next_on_line() { out.set_next_on_line(to_ak_node_id(id)); }
        if let Some(id) = node.previous_on_line() { out.set_previous_on_line(to_ak_node_id(id)); }
    }
    if node.more_ref().is_some() {
        convert_more(node, &mut out);
    }
    out
}

fn convert_more(node: &Node, out: &mut accesskit::Node) {
    let map_ids = |s: &[NodeId]| s.iter().copied().map(to_ak_node_id).collect::<Vec<_>>();
    if !node.controls().is_empty() { out.set_controls(map_ids(node.controls())); }
    if !node.details().is_empty() { out.set_details(map_ids(node.details())); }
    if !node.described_by().is_empty() { out.set_described_by(map_ids(node.described_by())); }
    if !node.flow_to().is_empty() { out.set_flow_to(map_ids(node.flow_to())); }
    if !node.labelled_by().is_empty() { out.set_labelled_by(map_ids(node.labelled_by())); }
    if !node.owns().is_empty() { out.set_owns(map_ids(node.owns())); }
    if !node.radio_group().is_empty() { out.set_radio_group(map_ids(node.radio_group())); }
    if let Some(id) = node.active_descendant() { out.set_active_descendant(to_ak_node_id(id)); }
    if let Some(id) = node.error_message() { out.set_error_message(to_ak_node_id(id)); }
    if let Some(id) = node.in_page_link_target() { out.set_in_page_link_target(to_ak_node_id(id)); }
    if let Some(id) = node.member_of() { out.set_member_of(to_ak_node_id(id)); }
    if let Some(id) = node.popup_for() { out.set_popup_for(to_ak_node_id(id)); }
    if let Some(v) = node.description() { out.set_description(v); }
    if let Some(v) = node.access_key() { out.set_access_key(v); }
    if let Some(v) = node.author_id() { out.set_author_id(v); }
    if let Some(v) = node.class_name() { out.set_class_name(v); }
    if let Some(v) = node.font_family() { out.set_font_family(v); }
    if let Some(v) = node.html_id() { out.set_html_id(v); }
    if let Some(v) = node.html_tag() { out.set_html_tag(v); }
    if let Some(v) = node.inner_html() { out.set_inner_html(v); }
    if let Some(v) = node.keyboard_shortcut() { out.set_keyboard_shortcut(v); }
    if let Some(v) = node.language() { out.set_language(v); }
    if let Some(v) = node.placeholder() { out.set_placeholder(v); }
    if let Some(v) = node.role_description() { out.set_role_description(v); }
    if let Some(v) = node.state_description() { out.set_state_description(v); }
    if let Some(v) = node.tooltip() { out.set_tooltip(v); }
    if let Some(v) = node.url() { out.set_url(v); }
    if let Some(v) = node.row_index_text() { out.set_row_index_text(v); }
    if let Some(v) = node.column_index_text() { out.set_column_index_text(v); }
    if let Some(v) = node.braille_label() { out.set_braille_label(v); }
    if let Some(v) = node.braille_role_description() { out.set_braille_role_description(v); }
    if let Some(v) = node.scroll_x() { out.set_scroll_x(v); }
    if let Some(v) = node.scroll_x_min() { out.set_scroll_x_min(v); }
    if let Some(v) = node.scroll_x_max() { out.set_scroll_x_max(v); }
    if let Some(v) = node.scroll_y() { out.set_scroll_y(v); }
    if let Some(v) = node.scroll_y_min() { out.set_scroll_y_min(v); }
    if let Some(v) = node.scroll_y_max() { out.set_scroll_y_max(v); }
    if let Some(v) = node.numeric_value() { out.set_numeric_value(v); }
    if let Some(v) = node.min_numeric_value() { out.set_min_numeric_value(v); }
    if let Some(v) = node.max_numeric_value() { out.set_max_numeric_value(v); }
    if let Some(v) = node.numeric_value_step() { out.set_numeric_value_step(v); }
    if let Some(v) = node.numeric_value_jump() { out.set_numeric_value_jump(v); }
    if let Some(v) = node.font_size() { out.set_font_size(v); }
    if let Some(v) = node.font_weight() { out.set_font_weight(v); }
    if let Some(v) = node.row_count() { out.set_row_count(v); }
    if let Some(v) = node.column_count() { out.set_column_count(v); }
    if let Some(v) = node.row_index() { out.set_row_index(v); }
    if let Some(v) = node.column_index() { out.set_column_index(v); }
    if let Some(v) = node.row_span() { out.set_row_span(v); }
    if let Some(v) = node.column_span() { out.set_column_span(v); }
    if let Some(v) = node.level() { out.set_level(v); }
    if let Some(v) = node.size_of_set() { out.set_size_of_set(v); }
    if let Some(v) = node.position_in_set() { out.set_position_in_set(v); }
    if let Some(v) = node.color_value() { out.set_color_value(to_ak_color(v)); }
    if let Some(v) = node.background_color() { out.set_background_color(to_ak_color(v)); }
    if let Some(v) = node.foreground_color() { out.set_foreground_color(to_ak_color(v)); }
    if let Some(v) = node.overline() { out.set_overline(to_ak_decoration(v)); }
    if let Some(v) = node.strikethrough() { out.set_strikethrough(to_ak_decoration(v)); }
    if let Some(v) = node.underline() { out.set_underline(to_ak_decoration(v)); }
    if let Some(v) = node.invalid() {
        out.set_invalid(match v {
            Invalid::True => accesskit::Invalid::True,
            Invalid::Grammar => accesskit::Invalid::Grammar,
            Invalid::Spelling => accesskit::Invalid::Spelling,
        });
    }
    if let Some(v) = node.toggled() {
        out.set_toggled(match v {
            Toggled::False => accesskit::Toggled::False,
            Toggled::True => accesskit::Toggled::True,
            Toggled::Mixed => accesskit::Toggled::Mixed,
        });
    }
    if let Some(v) = node.live() {
        out.set_live(match v {
            Live::Off => accesskit::Live::Off,
            Live::Polite => accesskit::Live::Polite,
            Live::Assertive => accesskit::Live::Assertive,
        });
    }
    if let Some(v) = node.text_direction() {
        out.set_text_direction(match v {
            TextDirection::LeftToRight => accesskit::TextDirection::LeftToRight,
            TextDirection::RightToLeft => accesskit::TextDirection::RightToLeft,
            TextDirection::TopToBottom => accesskit::TextDirection::TopToBottom,
            TextDirection::BottomToTop => accesskit::TextDirection::BottomToTop,
        });
    }
    if let Some(v) = node.orientation() {
        out.set_orientation(match v {
            Orientation::Horizontal => accesskit::Orientation::Horizontal,
            Orientation::Vertical => accesskit::Orientation::Vertical,
        });
    }
    if let Some(v) = node.sort_direction() {
        out.set_sort_direction(match v {
            SortDirection::Ascending => accesskit::SortDirection::Ascending,
            SortDirection::Descending => accesskit::SortDirection::Descending,
            SortDirection::Other => accesskit::SortDirection::Other,
        });
    }
    if let Some(v) = node.aria_current() {
        out.set_aria_current(match v {
            AriaCurrent::False => accesskit::AriaCurrent::False,
            AriaCurrent::True => accesskit::AriaCurrent::True,
            AriaCurrent::Page => accesskit::AriaCurrent::Page,
            AriaCurrent::Step => accesskit::AriaCurrent::Step,
            AriaCurrent::Location => accesskit::AriaCurrent::Location,
            AriaCurrent::Date => accesskit::AriaCurrent::Date,
            AriaCurrent::Time => accesskit::AriaCurrent::Time,
        });
    }
    if let Some(v) = node.auto_complete() {
        out.set_auto_complete(match v {
            AutoComplete::Inline => accesskit::AutoComplete::Inline,
            AutoComplete::List => accesskit::AutoComplete::List,
            AutoComplete::Both => accesskit::AutoComplete::Both,
        });
    }
    if let Some(v) = node.has_popup() {
        out.set_has_popup(match v {
            HasPopup::Menu => accesskit::HasPopup::Menu,
            HasPopup::Listbox => accesskit::HasPopup::Listbox,
            HasPopup::Tree => accesskit::HasPopup::Tree,
            HasPopup::Grid => accesskit::HasPopup::Grid,
            HasPopup::Dialog => accesskit::HasPopup::Dialog,
        });
    }
    if let Some(v) = node.list_style() {
        out.set_list_style(match v {
            ListStyle::Circle => accesskit::ListStyle::Circle,
            ListStyle::Disc => accesskit::ListStyle::Disc,
            ListStyle::Image => accesskit::ListStyle::Image,
            ListStyle::Numeric => accesskit::ListStyle::Numeric,
            ListStyle::Square => accesskit::ListStyle::Square,
            ListStyle::Other => accesskit::ListStyle::Other,
        });
    }
    if let Some(v) = node.text_align() {
        out.set_text_align(match v {
            TextAlign::Left => accesskit::TextAlign::Left,
            TextAlign::Right => accesskit::TextAlign::Right,
            TextAlign::Center => accesskit::TextAlign::Center,
            TextAlign::Justify => accesskit::TextAlign::Justify,
        });
    }
    if let Some(v) = node.vertical_offset() {
        out.set_vertical_offset(match v {
            VerticalOffset::Subscript => accesskit::VerticalOffset::Subscript,
            VerticalOffset::Superscript => accesskit::VerticalOffset::Superscript,
        });
    }
    if let Some(&t) = node.transform() { out.set_transform(to_ak_affine(t)); }
    if let Some(&s) = node.text_selection() { out.set_text_selection(to_ak_text_selection(s)); }
    if let Some(tid) = node.tree_id() { out.set_tree_id(to_ak_tree_id(tid)); }
    if !node.custom_actions().is_empty() {
        out.set_custom_actions(
            node.custom_actions()
                .iter()
                .map(|CustomAction { id, description }| accesskit::CustomAction {
                    id: *id,
                    description: description.clone(),
                })
                .collect::<Vec<_>>(),
        );
    }
}

pub fn to_ak_tree_info(info: TreeInfo) -> accesskit::TreeInfo {
    accesskit::TreeInfo {
        root: to_ak_node_id(info.root),
        toolkit_name: info.toolkit_name,
        toolkit_version: info.toolkit_version,
    }
}

pub fn to_ak_tree_update(update: TreeUpdate) -> accesskit::TreeUpdate {
    accesskit::TreeUpdate {
        nodes: update
            .nodes
            .into_iter()
            .map(|(id, n)| (to_ak_node_id(id), to_ak_node(&n)))
            .collect(),
        tree: update.tree.map(to_ak_tree_info),
        tree_id: to_ak_tree_id(update.tree_id),
        focus: to_ak_node_id(update.focus),
    }
}

/// Adapts a `rune_a11y::ActivationHandler` to upstream `accesskit::ActivationHandler`.
pub struct CompatActivation<H>(pub H);

impl<H: ActivationHandler> accesskit::ActivationHandler for CompatActivation<H> {
    fn request_initial_tree(&mut self) -> Option<accesskit::TreeUpdate> {
        self.0.request_initial_tree().map(to_ak_tree_update)
    }
}

/// Adapts a `rune_a11y::ActionHandler` to upstream `accesskit::ActionHandler`.
pub struct CompatActions<H>(pub H);

impl<H: ActionHandler> accesskit::ActionHandler for CompatActions<H> {
    fn do_action(&mut self, request: accesskit::ActionRequest) {
        self.0.do_action(from_ak_action_request(request));
    }
}

/// Adapts a `rune_a11y::DeactivationHandler` to upstream `accesskit::DeactivationHandler`.
pub struct CompatDeactivation<H>(pub H);

impl<H: DeactivationHandler> accesskit::DeactivationHandler for CompatDeactivation<H> {
    fn deactivate_accessibility(&mut self) {
        self.0.deactivate_accessibility();
    }
}