//! Node-level AT-SPI2 role, state, attribute, interface, bounds, and change-diff mapping.

use rune_core::fx::{FxHashMap, FxHashSet};

use crate::filter::{FilterResult, VisibleClip, common_filter as filter, visible_clip_rect};
use crate::geometry::{Affine, Point, Rect};
use crate::long_text::long_text;
use crate::model::NodeId;
use crate::roles::{Action, AriaCurrent, CustomAction, Live, Orientation, Role, Toggled};
use crate::tree::NodeRef;

use super::adapter::TreeAdapter;
use super::collection::is_collection_role;
use super::hypertext::has_links as has_hypertext_links;
use super::table::{is_table_cell, is_table_role};
use super::wire::{
    AtspiRole, CacheNode, CoordType, DocumentEvent, Interface, InterfaceSet, NodeIdOrRoot,
    ObjectEvent, Politeness, Property, State, StateSet, WindowBounds,
};

pub(crate) struct NodeWrapper<'a>(pub(crate) &'a NodeRef<'a>);

impl NodeWrapper<'_> {
    pub(crate) fn name(&self) -> Option<String> {
        if self.0.label_comes_from_value() {
            self.0.value()
        } else {
            self.0.label()
        }
    }

    pub(crate) fn description(&self) -> Option<String> {
        self.0.description()
    }

    pub(crate) fn parent_id(&self) -> Option<NodeId> {
        self.0.parent_id()
    }

    pub(crate) fn id(&self) -> NodeId {
        self.0.id()
    }

    pub(crate) fn cache_node(
        &self,
        adapter_id: usize,
        index_in_parent: i32,
        child_count: i32,
        window_focused: bool,
    ) -> CacheNode {
        let parent = self
            .0
            .filtered_parent(&filter)
            .map_or(NodeIdOrRoot::Root, |node| NodeIdOrRoot::Node(node.id()));
        CacheNode {
            adapter_id,
            id: self.id(),
            parent,
            index_in_parent,
            child_count,
            interfaces: self.interfaces(),
            name: self.name().unwrap_or_default(),
            description: self.description().unwrap_or_default(),
            role: self.role(),
            states: self.state(window_focused),
        }
    }

    fn filtered_child_ids(&self) -> impl DoubleEndedIterator<Item = NodeId> {
        self.0.filtered_children(&filter).map(|child| child.id())
    }

    pub(crate) fn role(&self) -> AtspiRole {
        if self.0.has_role_description() {
            return AtspiRole::Extended;
        }

        match self.0.role() {
            Role::Alert => AtspiRole::Notification,
            Role::AlertDialog => AtspiRole::Alert,
            Role::Application => AtspiRole::Embedded,
            Role::Comment => AtspiRole::Section,
            Role::Article => AtspiRole::Article,
            Role::Banner | Role::Header => AtspiRole::Landmark,
            Role::Blockquote => AtspiRole::BlockQuote,
            Role::Button => {
                if self.0.toggled().is_some() {
                    AtspiRole::ToggleButton
                } else {
                    AtspiRole::Button
                }
            }
            Role::DefaultButton => AtspiRole::Button,
            Role::Canvas => AtspiRole::Canvas,
            Role::Cell | Role::GridCell => AtspiRole::TableCell,
            Role::CheckBox => AtspiRole::CheckBox,
            Role::Switch => AtspiRole::ToggleButton,
            Role::ColorWell => AtspiRole::Button,
            Role::ColumnHeader => AtspiRole::ColumnHeader,
            Role::ComboBox | Role::EditableComboBox => AtspiRole::ComboBox,
            Role::Complementary => AtspiRole::Landmark,
            Role::ContentInfo | Role::Footer => AtspiRole::Landmark,
            Role::Definition => AtspiRole::DescriptionValue,
            Role::DescriptionList => AtspiRole::DescriptionList,
            Role::Details => AtspiRole::Panel,
            Role::Dialog => AtspiRole::Dialog,
            Role::Document => AtspiRole::DocumentFrame,
            Role::Form => AtspiRole::Form,
            Role::Figure | Role::Feed => AtspiRole::Panel,
            Role::GenericContainer => AtspiRole::Section,
            Role::Grid => AtspiRole::Table,
            Role::Group => AtspiRole::Panel,
            Role::Heading => AtspiRole::Heading,
            Role::Image => AtspiRole::Image,
            Role::TextRun => AtspiRole::Static,
            Role::Link => AtspiRole::Link,
            Role::List => AtspiRole::List,
            Role::ListBox => AtspiRole::ListBox,
            Role::ListBoxOption => AtspiRole::ListItem,
            Role::ListItem => AtspiRole::ListItem,
            Role::ListMarker => AtspiRole::Static,
            Role::Log => AtspiRole::Log,
            Role::Main => AtspiRole::Landmark,
            Role::Mark => AtspiRole::Mark,
            Role::Menu => AtspiRole::Menu,
            Role::MenuBar => AtspiRole::MenuBar,
            Role::MenuItem | Role::MenuListOption => AtspiRole::MenuItem,
            Role::MenuItemCheckBox => AtspiRole::CheckMenuItem,
            Role::MenuItemRadio => AtspiRole::RadioMenuItem,
            Role::Meter => AtspiRole::LevelBar,
            Role::Navigation => AtspiRole::Landmark,
            Role::Note => AtspiRole::Comment,
            Role::Pane | Role::ScrollView => AtspiRole::Panel,
            Role::Paragraph => AtspiRole::Paragraph,
            Role::ProgressIndicator => AtspiRole::ProgressBar,
            Role::RadioButton => AtspiRole::RadioButton,
            Role::RadioGroup => AtspiRole::Panel,
            Role::Region => AtspiRole::Landmark,
            Role::RootWebArea => AtspiRole::DocumentWeb,
            Role::Row => AtspiRole::TableRow,
            Role::RowGroup => AtspiRole::Panel,
            Role::RowHeader => AtspiRole::RowHeader,
            Role::Section => AtspiRole::Section,
            Role::SectionFooter => AtspiRole::Footer,
            Role::SectionHeader => AtspiRole::Header,
            Role::ScrollBar => AtspiRole::ScrollBar,
            Role::Search => AtspiRole::Landmark,
            Role::Slider => AtspiRole::Slider,
            Role::SpinButton => AtspiRole::SpinButton,
            Role::Splitter => AtspiRole::Separator,
            Role::Label => AtspiRole::Label,
            Role::Status => AtspiRole::StatusBar,
            Role::SvgRoot => AtspiRole::DocumentFrame,
            Role::Tab => AtspiRole::PageTab,
            Role::Table => AtspiRole::Table,
            Role::TabList => AtspiRole::PageTabList,
            Role::TabPanel => AtspiRole::ScrollPane,
            Role::Term => AtspiRole::DescriptionTerm,
            Role::TextInput
            | Role::MultilineTextInput
            | Role::SearchInput
            | Role::EmailInput
            | Role::NumberInput
            | Role::PhoneNumberInput
            | Role::UrlInput => AtspiRole::Entry,
            Role::DateInput
            | Role::DateTimeInput
            | Role::WeekInput
            | Role::MonthInput
            | Role::TimeInput => AtspiRole::DateEditor,
            Role::PasswordInput => AtspiRole::PasswordText,
            Role::Code => AtspiRole::Static,
            Role::Timer => AtspiRole::Timer,
            Role::Toolbar => AtspiRole::ToolBar,
            Role::Tooltip => AtspiRole::ToolTip,
            Role::Tree => AtspiRole::Tree,
            Role::TreeItem => AtspiRole::TreeItem,
            Role::TreeGrid => AtspiRole::TreeTable,
            Role::Window => AtspiRole::Frame,
            Role::Unknown => AtspiRole::Unknown,
            Role::Terminal => AtspiRole::Terminal,
        }
    }

    pub(crate) fn state(&self, is_window_focused: bool) -> StateSet {
        let state = self.0;
        let atspi_role = self.role();
        let mut atspi_state = StateSet::empty();
        if is_window_focused
            && ((state.parent_id().is_none() && state.role() == Role::Window)
                || (state.is_dialog()
                    && state.active_dialog().map(|d| d.id()) == Some(state.id())))
        {
            atspi_state.insert(State::Active);
        }
        if state.is_text_input() && !state.is_read_only() {
            atspi_state.insert(State::Editable);
        }
        if state.is_focusable(&filter) {
            atspi_state.insert(State::Focusable);
        }
        if filter(self.0) == FilterResult::Include {
            atspi_state.insert(State::Visible);
            if !matches!(visible_clip_rect(self.0), VisibleClip::Hidden) {
                atspi_state.insert(State::Showing);
            }
        }
        if state.is_required() {
            atspi_state.insert(State::Required);
        }
        if state.is_multiselectable() {
            atspi_state.insert(State::Multiselectable);
        }
        if let Some(orientation) = state.orientation() {
            atspi_state.insert(if orientation == Orientation::Horizontal {
                State::Horizontal
            } else {
                State::Vertical
            });
        }
        if atspi_role != AtspiRole::ToggleButton && state.toggled().is_some() {
            atspi_state.insert(State::Checkable);
        }
        if state.is_busy() {
            atspi_state.insert(State::Busy);
        }
        if state.is_modal() {
            atspi_state.insert(State::Modal);
        }
        if let Some(expanded) = state.data().is_expanded() {
            atspi_state.insert(State::Expandable);
            if expanded {
                atspi_state.insert(State::Expanded);
            }
        }
        if let Some(selected) = state.is_selected() {
            if !state.is_disabled() {
                atspi_state.insert(State::Selectable);
            }
            if selected {
                atspi_state.insert(State::Selected);
            }
        }
        if state.is_text_input() {
            atspi_state.insert(State::SelectableText);
            atspi_state.insert(if state.is_multiline() {
                State::MultiLine
            } else {
                State::SingleLine
            });
        }
        if state.role() == Role::ProgressIndicator && state.numeric_value().is_none() {
            atspi_state.insert(State::Indeterminate);
        }
        match state.toggled() {
            Some(Toggled::Mixed) => atspi_state.insert(State::Indeterminate),
            Some(Toggled::True) if atspi_role == AtspiRole::ToggleButton => {
                atspi_state.insert(State::Pressed);
            }
            Some(Toggled::True) => atspi_state.insert(State::Checked),
            _ => {}
        }
        if !state.is_disabled() {
            if state.is_read_only_supported() && state.is_read_only() {
                atspi_state.insert(State::ReadOnly);
            } else {
                atspi_state.insert(State::Enabled);
                atspi_state.insert(State::Sensitive);
            }
        }
        if state.is_focused() {
            atspi_state.insert(State::Focused);
        }
        atspi_state
    }

    fn position_in_set(&self) -> Option<String> {
        self.0
            .position_in_set()
            .and_then(|p| p.checked_add(1))
            .map(|p| p.to_string())
    }

    fn size_of_set(&self) -> Option<String> {
        // Read an item's own `size_of_set` before falling back to the enclosing container so
        // levelled items in a flat tree report their own level's set size without leaking
        // container counts onto containers.
        (self.0.is_item_like() || self.0.role() == Role::Row)
            .then(|| self.0.size_of_set())
            .flatten()
            .or_else(|| self.0.size_of_set_from_container(&filter))
            .map(|s| s.to_string())
    }

    fn aria_current(&self) -> Option<&'static str> {
        match self.0.aria_current()? {
            AriaCurrent::False => None,
            AriaCurrent::True => Some("true"),
            AriaCurrent::Page => Some("page"),
            AriaCurrent::Step => Some("step"),
            AriaCurrent::Location => Some("location"),
            AriaCurrent::Date => Some("date"),
            AriaCurrent::Time => Some("time"),
        }
    }

    pub(crate) fn attributes(&self) -> FxHashMap<&'static str, String> {
        let mut attributes = FxHashMap::default();
        if let Some(placeholder) = self.0.placeholder() {
            attributes.insert("placeholder-text", placeholder.to_string());
        }
        if let Some(value_text) = self.value_text() {
            attributes.insert("valuetext", value_text.to_string());
        }
        if let Some(position_in_set) = self.position_in_set() {
            attributes.insert("posinset", position_in_set);
        }
        if let Some(size_of_set) = self.size_of_set() {
            attributes.insert("setsize", size_of_set);
        }
        if let Some(current) = self.aria_current() {
            attributes.insert("current", current.to_string());
        }
        if let Some(shortcut) = self.0.keyboard_shortcut() {
            attributes.insert("keyshortcuts", shortcut.to_owned());
        }
        if self.0.role() == Role::Mark {
            attributes.insert("xml-roles", "mark".to_string());
        }
        if self.0.role() == Role::Heading {
            attributes.insert(
                "level",
                self.0
                    .level()
                    .map_or(2, |l| l.saturating_add(1))
                    .clamp(1, 9)
                    .to_string(),
            );
        }
        attributes
    }

    fn is_root(&self) -> bool {
        self.0.is_root()
    }

    pub(crate) fn custom_actions(&self) -> &[CustomAction] {
        if self.0.supports_action(Action::CustomAction, &filter) {
            self.0.data().custom_actions()
        } else {
            &[]
        }
    }

    pub(crate) fn supports_action(&self) -> bool {
        self.0.is_clickable(&filter) || !self.custom_actions().is_empty()
    }

    pub(crate) fn supports_collection(&self) -> bool {
        is_collection_role(self.0.role())
    }

    pub(crate) fn supports_component(&self) -> bool {
        self.0.raw_bounds().is_some() || self.is_root()
    }

    pub(crate) fn supports_document(&self) -> bool {
        matches!(self.0.role(), Role::Document | Role::RootWebArea)
    }

    pub(crate) fn supports_editable_text(&self) -> bool {
        self.0.is_text_input() && self.supports_text()
    }

    /// Expose `Hyperlink` on all `Role::Link` nodes (including href-less action links) so every
    /// target returned by `Hypertext::GetLink` serves `org.a11y.atspi.Hyperlink`.
    pub(crate) fn supports_hyperlink(&self) -> bool {
        self.0.role() == Role::Link
    }

    pub(crate) fn supports_hypertext(&self) -> bool {
        self.supports_text() && has_hypertext_links(self.0)
    }

    pub(crate) fn supports_image(&self) -> bool {
        matches!(self.0.role(), Role::Canvas | Role::Image | Role::SvgRoot)
    }

    pub(crate) fn supports_selection(&self) -> bool {
        self.0.is_container_with_selectable_children()
    }

    pub(crate) fn supports_text(&self) -> bool {
        self.0.supports_text_ranges() || long_text(self.0).is_some()
    }

    pub(crate) fn supports_value(&self) -> bool {
        self.current_value().is_some()
    }

    pub(crate) fn interfaces(&self) -> InterfaceSet {
        let mut interfaces = InterfaceSet::new(Interface::Accessible);
        if self.supports_action() {
            interfaces.insert(Interface::Action);
        }
        if self.supports_collection() {
            interfaces.insert(Interface::Collection);
        }
        if self.supports_component() {
            interfaces.insert(Interface::Component);
        }
        if self.supports_document() {
            interfaces.insert(Interface::Document);
        }
        if self.supports_editable_text() {
            interfaces.insert(Interface::EditableText);
        }
        if self.supports_hyperlink() {
            interfaces.insert(Interface::Hyperlink);
        }
        let supports_text = self.supports_text();
        if supports_text && has_hypertext_links(self.0) {
            interfaces.insert(Interface::Hypertext);
        }
        if self.supports_image() {
            interfaces.insert(Interface::Image);
        }
        if self.supports_selection() {
            interfaces.insert(Interface::Selection);
        }
        if supports_text {
            interfaces.insert(Interface::Text);
        }
        if self.supports_value() {
            interfaces.insert(Interface::Value);
        }
        if is_table_role(self.0.role()) {
            interfaces.insert(Interface::Table);
        }
        if is_table_cell(self.0) {
            interfaces.insert(Interface::TableCell);
        }
        interfaces
    }

    pub(crate) fn live(&self) -> Politeness {
        match self.0.live() {
            Live::Off => Politeness::None,
            Live::Polite => Politeness::Polite,
            Live::Assertive => Politeness::Assertive,
        }
    }

    pub(crate) fn n_actions(&self) -> i32 {
        let base = usize::from(self.0.is_clickable(&filter));
        i32::try_from(base.saturating_add(self.custom_actions().len())).unwrap_or(i32::MAX)
    }

    pub(crate) fn get_action_name(&self, index: i32) -> String {
        if index < 0 {
            return String::new();
        }
        let clickable = self.0.is_clickable(&filter);
        if clickable && index == 0 {
            return String::from("click");
        }
        let custom_idx = (index - i32::from(clickable)) as usize;
        self.custom_actions()
            .get(custom_idx)
            .map(|a| a.description.clone())
            .unwrap_or_default()
    }

    pub(crate) fn get_action_key_binding(&self, index: i32) -> String {
        if index == 0 && self.0.is_clickable(&filter) {
            self.0.keyboard_shortcut().unwrap_or_default().to_owned()
        } else {
            String::new()
        }
    }

    fn raw_bounds_and_transform(&self) -> (Option<Rect>, Affine) {
        (self.0.raw_bounds(), self.0.direct_transform())
    }

    pub(crate) fn extents(
        &self,
        window_bounds: &WindowBounds,
        coord_type: CoordType,
    ) -> Option<Rect> {
        let mut bounds = self.0.bounding_box();
        if self.is_root() {
            let window_bounds = window_bounds.inner.with_origin(Point::ZERO);
            if !window_bounds.is_empty() {
                if let Some(bounds) = &mut bounds {
                    bounds.x0 = bounds.x0.min(window_bounds.x1);
                    bounds.y0 = bounds.y0.min(window_bounds.y1);
                    bounds.x1 = bounds.x1.min(window_bounds.x1);
                    bounds.y1 = bounds.y1.min(window_bounds.y1);
                } else {
                    bounds = Some(window_bounds);
                }
            }
        }
        bounds.map(|bounds| {
            let new_origin = window_bounds.tree_point_to_atspi_point(
                bounds.origin(),
                self.0.filtered_parent(&filter),
                coord_type,
            );
            bounds.with_origin(new_origin)
        })
    }

    pub(crate) fn document_attributes(&self) -> FxHashMap<&'static str, String> {
        let mut attributes = FxHashMap::default();
        if let Some(title) = self.0.label() {
            attributes.insert("Title", title);
        }
        if let Some(uri) = self.0.url() {
            attributes.insert("URI", uri.to_string());
        }
        attributes
    }

    pub(crate) fn document_attribute_value(&self, name: &str) -> Option<String> {
        self.document_attributes()
            .into_iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value)
    }

    pub(crate) fn current_value(&self) -> Option<f64> {
        self.0.numeric_value().filter(|v| v.is_finite())
    }

    /// Human-readable value text (`valuetext` / `Value.Text`) for nodes exposing `Value`.
    /// Excludes password inputs (never leak raw values) and label-from-value nodes, and reads
    /// `raw_value()` directly so controls without an explicit value string do not echo text runs.
    pub(crate) fn value_text(&self) -> Option<&str> {
        if !self.supports_value() || self.0.is_password_input() || self.0.label_comes_from_value() {
            return None;
        }
        self.0.raw_value().filter(|v| !v.is_empty())
    }

    pub(crate) fn notify_changes(
        &self,
        window_bounds: &WindowBounds,
        adapter: &TreeAdapter,
        old: &NodeWrapper<'_>,
    ) {
        self.notify_state_changes(adapter, old);
        self.notify_property_changes(adapter, old);
        self.notify_bounds_changes(window_bounds, adapter, old);
        self.notify_children_changes(adapter, old);
        self.notify_document_changes(adapter, old);
    }

    fn notify_state_changes(&self, adapter: &TreeAdapter, old: &NodeWrapper<'_>) {
        let old_state = old.state(true);
        let new_state = self.state(true);
        let changed_states = old_state ^ new_state;
        for state in changed_states.iter() {
            if state == State::Focused {
                continue;
            }
            adapter.emit_object_event(
                self.id(),
                ObjectEvent::StateChanged(state, new_state.contains(state)),
            );
        }
    }

    fn notify_property_changes(&self, adapter: &TreeAdapter, old: &NodeWrapper<'_>) {
        let name = self.name();
        if name != old.name() {
            let name = name.unwrap_or_default();
            adapter.emit_object_event(
                self.id(),
                ObjectEvent::PropertyChanged(Property::Name(name.clone())),
            );
            let live = self.live();
            if live != Politeness::None {
                adapter.emit_object_event(self.id(), ObjectEvent::Announcement(name, live));
            }
        }
        let description = self.description();
        if description != old.description() {
            adapter.emit_object_event(
                self.id(),
                ObjectEvent::PropertyChanged(Property::Description(
                    description.unwrap_or_default(),
                )),
            );
        }
        if self.parent_id() != old.parent_id() {
            let parent = self
                .0
                .filtered_parent(&filter)
                .map_or(NodeIdOrRoot::Root, |node| NodeIdOrRoot::Node(node.id()));
            adapter.emit_object_event(
                self.id(),
                ObjectEvent::PropertyChanged(Property::Parent(parent)),
            );
        }
        let role = self.role();
        if role != old.role() {
            adapter.emit_object_event(self.id(), ObjectEvent::PropertyChanged(Property::Role(role)));
        }
        if let Some(value) = self.current_value()
            && (Some(value) != old.current_value() || self.value_text() != old.value_text())
        {
            adapter.emit_object_event(
                self.id(),
                ObjectEvent::PropertyChanged(Property::Value(value)),
            );
        }
    }

    fn notify_bounds_changes(
        &self,
        window_bounds: &WindowBounds,
        adapter: &TreeAdapter,
        old: &NodeWrapper<'_>,
    ) {
        if self.raw_bounds_and_transform() != old.raw_bounds_and_transform()
            && let Some(extents) = self.extents(window_bounds, CoordType::Window)
        {
            adapter.emit_object_event(self.id(), ObjectEvent::BoundsChanged(extents.into()));
        }
    }

    fn notify_document_changes(&self, adapter: &TreeAdapter, old: &NodeWrapper<'_>) {
        if self.supports_document() && old.0.is_busy() && !self.0.is_busy() {
            adapter.emit_document_event(self.id(), DocumentEvent::LoadComplete);
        }
    }

    fn notify_children_changes(&self, adapter: &TreeAdapter, old: &NodeWrapper<'_>) {
        const LINEAR_DIFF_LIMIT: usize = 16;
        let mut old_iter = old.filtered_child_ids();
        let mut new_iter = self.filtered_child_ids();
        let mut prefix = 0;
        let (first_old, first_new) = loop {
            match (old_iter.next(), new_iter.next()) {
                (Some(a), Some(b)) if a == b => prefix += 1,
                (None, None) => return,
                pair => break pair,
            }
        };
        let old_tail: Vec<NodeId> = first_old.into_iter().chain(old_iter).collect();
        let new_tail: Vec<NodeId> = first_new.into_iter().chain(new_iter).collect();
        let suffix = old_tail
            .iter()
            .rev()
            .zip(new_tail.iter().rev())
            .take_while(|(a, b)| a == b)
            .count();
        let old_mid = &old_tail[..old_tail.len() - suffix];
        let new_mid = &new_tail[..new_tail.len() - suffix];
        let id = self.id();
        if old_mid.is_empty()
            || new_mid.is_empty()
            || (old_mid.len() <= LINEAR_DIFF_LIMIT && new_mid.len() <= LINEAR_DIFF_LIMIT)
        {
            for (offset, &child) in new_mid.iter().enumerate() {
                if !old_mid.contains(&child) {
                    adapter.emit_object_event(id, ObjectEvent::ChildAdded(prefix + offset, child));
                }
            }
            for &child in old_mid {
                if !new_mid.contains(&child) {
                    adapter.emit_object_event(id, ObjectEvent::ChildRemoved(child));
                }
            }
            return;
        }
        let old_set: FxHashSet<NodeId> = old_mid.iter().copied().collect();
        for (offset, &child) in new_mid.iter().enumerate() {
            if !old_set.contains(&child) {
                adapter.emit_object_event(id, ObjectEvent::ChildAdded(prefix + offset, child));
            }
        }
        drop(old_set);
        let new_set: FxHashSet<NodeId> = new_mid.iter().copied().collect();
        for &child in old_mid {
            if !new_set.contains(&child) {
                adapter.emit_object_event(id, ObjectEvent::ChildRemoved(child));
            }
        }
    }
}
