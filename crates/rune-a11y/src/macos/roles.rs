//! macOS `NSAccessibility` role, subrole, value, aria-current, and scroll-action mappings.

#![allow(unsafe_code)]

use objc2_app_kit::*;
use objc2_foundation::{NSString, ns_string};

use crate::{
    Action, AriaCurrent, FilterResult, NodeRef, Role, TextSelection, Toggled,
    common_filter as filter,
};

pub(crate) const SCROLL_TO_VISIBLE_ACTION: &str = "AXScrollToVisible";
pub(crate) const SCROLL_UP_BY_PAGE_ACTION: &str = "AXScrollUpByPage";
pub(crate) const SCROLL_DOWN_BY_PAGE_ACTION: &str = "AXScrollDownByPage";
pub(crate) const SCROLL_LEFT_BY_PAGE_ACTION: &str = "AXScrollLeftByPage";
pub(crate) const SCROLL_RIGHT_BY_PAGE_ACTION: &str = "AXScrollRightByPage";

pub(crate) fn scroll_page_actions() -> [(&'static NSString, Action); 4] {
    [
        (ns_string!(SCROLL_UP_BY_PAGE_ACTION), Action::ScrollUp),
        (ns_string!(SCROLL_DOWN_BY_PAGE_ACTION), Action::ScrollDown),
        (ns_string!(SCROLL_LEFT_BY_PAGE_ACTION), Action::ScrollLeft),
        (ns_string!(SCROLL_RIGHT_BY_PAGE_ACTION), Action::ScrollRight),
    ]
}

pub(crate) fn axis_can_scroll(min: Option<f64>, max: Option<f64>) -> bool {
    min.is_none_or(f64::is_finite)
        && max.is_none_or(f64::is_finite)
        && match (min, max) {
            (Some(min), Some(max)) => max > min,
            _ => true,
        }
}

pub(crate) fn supports_scroll_page_action(node: &NodeRef<'_>, action: Action) -> bool {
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

pub(crate) fn aria_current_str(node: &NodeRef<'_>) -> Option<&'static str> {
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

pub(crate) fn default_role_description(role: Role) -> Option<&'static str> {
    match role {
        Role::Feed => Some("feed"),
        _ => None,
    }
}

pub(crate) fn ns_role(node: &NodeRef<'_>) -> &'static NSAccessibilityRole {
    let role = node.role();
    // SAFETY: `NSAccessibility*Role` extern statics are immutable AppKit string constants.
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
            Role::Feed => NSAccessibilityGroupRole,
            Role::FigureCaption => NSAccessibilityGroupRole,
            Role::Figure => NSAccessibilityGroupRole,
            Role::Footer => NSAccessibilityGroupRole,
            Role::Form => NSAccessibilityGroupRole,
            Role::Grid => NSAccessibilityTableRole,
            Role::Group => NSAccessibilityGroupRole,
            Role::Header => NSAccessibilityGroupRole,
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

pub(crate) fn label_is_exposed_in_value(role: Role) -> bool {
    matches!(
        role,
        Role::Label
            | Role::ListBoxOption
            | Role::ListMarker
            | Role::MenuListOption
            | Role::TitleBar
    )
}

pub(crate) fn ns_sub_role(node: &NodeRef<'_>) -> Option<&'static NSAccessibilitySubrole> {
    let role = node.role();
    // SAFETY: `NSAccessibility*Subrole` extern statics are immutable AppKit string constants.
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

pub(crate) fn can_be_focused(node: &NodeRef<'_>) -> bool {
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
            return Some(Value::Bool(self.0.is_selected().unwrap_or(false)));
        }
        if label_is_exposed_in_value(self.0.role())
            && let Some(label) = self.0.label()
        {
            return Some(Value::String(label));
        }
        if self.0.role() == Role::Heading {
            return Some(Value::Number(
                self.0.level().map_or(2, |l| l + 1).clamp(1, 9) as f64,
            ));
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

    pub(crate) fn is_container_with_selectable_children(&self) -> bool {
        self.0.is_container_with_selectable_children() && self.0.role() != Role::TabList
    }

    pub(crate) fn is_item_like(&self) -> bool {
        self.0.is_item_like() && self.0.role() != Role::Tab
    }
}