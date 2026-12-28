use crate::a11y::Role;

use crate::LiveRegion;

/// How a Rune role string resolves to an AccessKit `Role` given the element's context.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum AkRole {
    /// Always resolves to this AccessKit role.
    Fixed(Role),
    /// Button that promotes to `Role::DefaultButton` when `cx.default_button` is set.
    Button,
    /// Decorative icon: `Role::Image` when labelled or keyed, omitted otherwise.
    Icon,
    /// Optional separator grip (such as `sidebar-grip`): `Role::Splitter` when pressable,
    /// focusable, labelled, or keyed; omitted when bare.
    Separator,
    /// Wrapper around a text field: kept as a group when keyed, omitted otherwise.
    TextBoxWrapper,
    /// Explicitly omitted from the tree (`"none"`, `"presentation"`).
    Omit,
    /// Plain layout container (`"group"`), resolved from context via `group(cx)`.
    Group,
    /// Role with no fixed AccessKit mapping: uses the unknown-role fallback.
    Fallback,
}

/// Canonical metadata for one Rune accessibility role string.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub struct RoleSpec {
    /// Rune role string (`El::role`).
    pub name: &'static str,
    /// AccessKit mapping strategy.
    pub ak: AkRole,
    /// Warn in debug builds when focusable and nameless (`a11y::node::a11y_warn_nameless`).
    pub warn_nameless: bool,
    /// Default live-region politeness when `El::live_region` is unset.
    pub default_live: Option<LiveRegion>,
    /// Web DOM mirror/export container HTML tag (`main`, `nav`, `section`, `ul`, `div`, ...).
    pub container_tag: Option<&'static str>,
    /// Explicit ARIA role carried by a container `div` (tables, listbox, dialogs).
    pub container_aria: Option<&'static str>,
    /// ARIA role carried by a mirrored button when Rune's role is a control (`option`, `tab`, ...).
    pub web_control_role: Option<&'static str>,
    /// Web page text-selection: controls that keep the pointer even without their own handler.
    pub takes_pointer: bool,
}

impl RoleSpec {
    const fn new(name: &'static str, ak: AkRole) -> Self {
        Self {
            name,
            ak,
            warn_nameless: false,
            default_live: None,
            container_tag: None,
            container_aria: None,
            web_control_role: None,
            takes_pointer: false,
        }
    }

    const fn role(name: &'static str, role: Role) -> Self {
        Self::new(name, AkRole::Fixed(role))
    }

    const fn warn_nameless(mut self) -> Self {
        self.warn_nameless = true;
        self
    }

    /// A live region, mirrored as a role-carrying container `div`.
    const fn live(mut self, live: LiveRegion) -> Self {
        self.default_live = Some(live);
        self.aria_container()
    }

    const fn container(mut self, tag: &'static str) -> Self {
        self.container_tag = Some(tag);
        self
    }

    /// A role-carrying container `div` (listbox, dialogs, and table parts whose CSS display
    /// controls layout independently of HTML table semantics).
    const fn aria_container(mut self) -> Self {
        self.container_tag = Some("div");
        self.container_aria = Some(self.name);
        self
    }

    const fn web_control(mut self) -> Self {
        self.web_control_role = Some(self.name);
        self
    }

    const fn pointer(mut self) -> Self {
        self.takes_pointer = true;
        self
    }

    /// A pressable control mirrored as a role-carrying button that warns when nameless.
    const fn control(self) -> Self {
        self.warn_nameless().web_control().pointer()
    }
}

pub(super) const ROLES_LEN: usize = 90;

/// Compile-time source of [`ROLES`] for `const fn` table generation inside `roles.rs`.
pub(super) const ROLES_DATA: [RoleSpec; ROLES_LEN] = [
    RoleSpec::new("group", AkRole::Group),
    RoleSpec::role("text", Role::Label),
    RoleSpec::new("button", AkRole::Button)
        .warn_nameless()
        .pointer(),
    RoleSpec::new("icon", AkRole::Icon),
    RoleSpec::role("image", Role::Image),
    RoleSpec::new("textbox", AkRole::TextBoxWrapper).pointer(),
    RoleSpec::role("slider", Role::Slider).control(),
    RoleSpec::role("option", Role::ListBoxOption).control(),
    RoleSpec::role("list", Role::List).container("ul"),
    RoleSpec::role("listbox", Role::ListBox).aria_container(),
    RoleSpec::role("dialog", Role::Dialog).aria_container(),
    RoleSpec::role("listitem", Role::ListItem).container("li"),
    RoleSpec::role("list-marker", Role::ListMarker),
    RoleSpec::role("heading", Role::Heading),
    RoleSpec::role("tab", Role::Tab).control(),
    RoleSpec::role("region", Role::Region).container("section"),
    RoleSpec::role("alert", Role::Alert).live(LiveRegion::Assertive),
    RoleSpec::role("mark", Role::Mark).aria_container(),
    RoleSpec::role("switch", Role::Switch).control(),
    RoleSpec::role("link", Role::Link).control(),
    RoleSpec::role("menuitem", Role::MenuItem).control(),
    RoleSpec::role("radio", Role::RadioButton).control(),
    RoleSpec::role("menu", Role::Menu).aria_container(),
    RoleSpec::role("status", Role::Status).live(LiveRegion::Polite),
    RoleSpec::role("tree", Role::Tree).aria_container(),
    RoleSpec::role("main", Role::Main).container("main"),
    RoleSpec::role("row", Role::Row).aria_container(),
    RoleSpec::role("treeitem", Role::TreeItem)
        .warn_nameless()
        .web_control(),
    RoleSpec::role("checkbox", Role::CheckBox).control(),
    RoleSpec::role("toolbar", Role::Toolbar).aria_container(),
    RoleSpec::role("radiogroup", Role::RadioGroup).aria_container(),
    RoleSpec::role("progressbar", Role::ProgressIndicator),
    RoleSpec::role("note", Role::Note).aria_container(),
    RoleSpec::role("combobox", Role::ComboBox).control(),
    RoleSpec::role("gridcell", Role::GridCell).aria_container(),
    RoleSpec::role("code", Role::Code).aria_container(),
    RoleSpec::role("columnheader", Role::ColumnHeader).aria_container(),
    RoleSpec::role("separator", Role::Splitter).aria_container(),
    RoleSpec::role("tablist", Role::TabList).aria_container(),
    RoleSpec::role("segment", Role::RadioButton).warn_nameless(),
    RoleSpec::role("window", Role::Window),
    RoleSpec::role("navigation", Role::Navigation).container("nav"),
    RoleSpec::role("grid", Role::Grid).aria_container(),
    RoleSpec::new("none", AkRole::Omit),
    RoleSpec::role("img", Role::Image),
    RoleSpec::role("tooltip", Role::Tooltip),
    RoleSpec::role("canvas", Role::Canvas),
    RoleSpec::role("document", Role::Document).aria_container(),
    RoleSpec::role("figure", Role::Figure).container("figure"),
    RoleSpec::role("table", Role::Table).aria_container(),
    RoleSpec::role("search", Role::Search).aria_container(),
    RoleSpec::new("searchbox", AkRole::TextBoxWrapper).pointer(),
    RoleSpec::role("complementary", Role::Complementary).container("aside"),
    RoleSpec::role("blockquote", Role::Blockquote).container("blockquote"),
    RoleSpec::role("menuitemcheckbox", Role::MenuItemCheckBox).control(),
    RoleSpec::role("menuitemradio", Role::MenuItemRadio).control(),
    RoleSpec::role("scrollbar", Role::ScrollBar).control(),
    RoleSpec::role("spinbutton", Role::SpinButton).control(),
    RoleSpec::role("tabpanel", Role::TabPanel).aria_container(),
    RoleSpec::role("article", Role::Article).container("article"),
    RoleSpec::role("terminal", Role::Terminal),
    RoleSpec::role("banner", Role::Banner).container("header"),
    RoleSpec::role("form", Role::Form).aria_container(),
    RoleSpec::role("contentinfo", Role::ContentInfo).container("footer"),
    RoleSpec::role("alertdialog", Role::AlertDialog).aria_container(),
    RoleSpec::role("log", Role::Log).live(LiveRegion::Polite),
    RoleSpec::role("feed", Role::Feed).aria_container(),
    // Rune component aliases and less frequent ARIA roles.
    RoleSpec::new("toggle", AkRole::Button).warn_nameless(),
    RoleSpec::new("swatch", AkRole::Button).warn_nameless(),
    RoleSpec::new("sidebar-toggle", AkRole::Button).warn_nameless(),
    RoleSpec::role("segmented", Role::RadioGroup),
    RoleSpec::role("section-header", Role::Heading),
    RoleSpec::role("label", Role::Label),
    RoleSpec::role("paragraph", Role::Paragraph),
    RoleSpec::role("sidebar-list", Role::List).container("ul"),
    RoleSpec::role("treegrid", Role::TreeGrid).aria_container(),
    RoleSpec::role("rowgroup", Role::RowGroup).aria_container(),
    RoleSpec::role("cell", Role::Cell).aria_container(),
    RoleSpec::role("rowheader", Role::RowHeader).aria_container(),
    RoleSpec::role("menubar", Role::MenuBar).aria_container(),
    RoleSpec::role("timer", Role::Timer),
    RoleSpec::role("meter", Role::Meter),
    RoleSpec::role("description-list", Role::DescriptionList).container("dl"),
    RoleSpec::role("term", Role::Term).container("dt"),
    RoleSpec::role("definition", Role::Definition).container("dd"),
    RoleSpec::new("sidebar-grip", AkRole::Separator),
    RoleSpec::new("presentation", AkRole::Omit),
    RoleSpec::role("application", Role::Application).aria_container(),
    RoleSpec::role("pane", Role::Pane),
    RoleSpec::role("root_web_area", Role::RootWebArea),
];

static ROLES_TABLE: [RoleSpec; ROLES_LEN] = ROLES_DATA;

/// Every known Rune role and its metadata.
///
/// `el::rare::RoleTag` indexes directly into this table (with frequent roles at the front), and
/// `index`, `spec`, and `intern_role` look up into a compile-time hash table derived from it.
#[doc(hidden)] pub const ROLES: &[RoleSpec] = &ROLES_TABLE;
