//! Single source of truth for Rune's accessibility role metadata: AccessKit role mapping,
//! compact `RoleTag` indexing, debug nameless-control warnings, default live-region politeness,
//! web DOM/ARIA mirror projection, and AccessKit role traits.

use accesskit::Role;

use crate::LiveRegion;

/// What an element's role string says, given what else the element is.
pub(crate) struct RoleCtx {
    pub pressable: bool,
    /// It takes keyboard focus (`El::focusable`, or a pressable control under `Cx::web_focus`).
    pub focusable: bool,
    pub input: bool,
    pub multiline: bool,
    pub secure: bool,
    pub scrolls: bool,
    pub modal: bool,
    pub default_button: bool,
    pub labelled: bool,
    pub keyed: bool,
    pub has_text: bool,
    /// It shows a picture or video (`El::pixels`, `El::video`).
    pub image: bool,
}

/// How a Rune role string resolves to an AccessKit `Role` given the element's context.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AkRole {
    /// Always resolves to this AccessKit role.
    Fixed(Role),
    /// Button that promotes to `Role::DefaultButton` when `cx.default_button` is set.
    Button,
    /// Decorative icon: `Role::Image` when labelled or keyed, omitted otherwise.
    Icon,
    /// Separator: `Role::Splitter` when pressable, focusable, labelled, or keyed; omitted when
    /// bare so purely decorative unlabelled hairlines stay out of the tree.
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
pub(crate) struct RoleSpec {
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

    const fn live(mut self, live: LiveRegion) -> Self {
        self.default_live = Some(live);
        self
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
}

/// Every known Rune role and its metadata.
///
/// `el::rare::RoleTag` indexes directly into this table (with frequent roles at the front), and
/// `index`, `spec`, and `intern_role` look up into a compile-time hash table derived from it.
pub(crate) const ROLES: &[RoleSpec] = &[
    RoleSpec::new("group", AkRole::Group),
    RoleSpec::role("text", Role::Label),
    RoleSpec::new("button", AkRole::Button)
        .warn_nameless()
        .pointer(),
    RoleSpec::new("icon", AkRole::Icon),
    RoleSpec::role("image", Role::Image),
    RoleSpec::new("textbox", AkRole::TextBoxWrapper).pointer(),
    RoleSpec::role("slider", Role::Slider)
        .warn_nameless()
        .web_control()
        .pointer(),
    RoleSpec::role("option", Role::ListBoxOption)
        .warn_nameless()
        .web_control()
        .pointer(),
    RoleSpec::role("list", Role::List).container("ul"),
    RoleSpec::role("listbox", Role::ListBox).aria_container(),
    RoleSpec::role("dialog", Role::Dialog).aria_container(),
    RoleSpec::role("listitem", Role::ListItem).container("li"),
    RoleSpec::role("list-marker", Role::ListMarker),
    RoleSpec::role("heading", Role::Heading),
    RoleSpec::role("tab", Role::Tab)
        .warn_nameless()
        .web_control()
        .pointer(),
    RoleSpec::role("region", Role::Region).container("section"),
    RoleSpec::role("alert", Role::Alert)
        .live(LiveRegion::Assertive)
        .aria_container(),
    RoleSpec::role("mark", Role::Label),
    RoleSpec::role("switch", Role::Switch)
        .warn_nameless()
        .web_control()
        .pointer(),
    RoleSpec::role("link", Role::Link).warn_nameless().pointer(),
    RoleSpec::role("menuitem", Role::MenuItem)
        .warn_nameless()
        .web_control()
        .pointer(),
    RoleSpec::role("radio", Role::RadioButton)
        .warn_nameless()
        .web_control()
        .pointer(),
    RoleSpec::role("menu", Role::Menu).aria_container(),
    RoleSpec::role("status", Role::Status)
        .live(LiveRegion::Polite)
        .aria_container(),
    RoleSpec::role("tree", Role::Tree).aria_container(),
    RoleSpec::role("main", Role::Main).container("main"),
    RoleSpec::role("row", Role::Row).aria_container(),
    RoleSpec::role("treeitem", Role::TreeItem)
        .warn_nameless()
        .web_control(),
    RoleSpec::role("checkbox", Role::CheckBox)
        .warn_nameless()
        .web_control()
        .pointer(),
    RoleSpec::role("toolbar", Role::Toolbar).aria_container(),
    RoleSpec::role("radiogroup", Role::RadioGroup).aria_container(),
    RoleSpec::role("progressbar", Role::ProgressIndicator),
    RoleSpec::role("note", Role::Note),
    RoleSpec::role("combobox", Role::ComboBox)
        .warn_nameless()
        .web_control()
        .pointer(),
    RoleSpec::role("gridcell", Role::GridCell).aria_container(),
    RoleSpec::role("code", Role::Code),
    RoleSpec::role("columnheader", Role::ColumnHeader).aria_container(),
    RoleSpec::new("separator", AkRole::Separator),
    RoleSpec::role("tablist", Role::TabList).aria_container(),
    RoleSpec::role("segment", Role::RadioButton).warn_nameless(),
    RoleSpec::role("window", Role::Window),
    RoleSpec::role("navigation", Role::Navigation).container("nav"),
    RoleSpec::role("grid", Role::Grid).aria_container(),
    RoleSpec::new("none", AkRole::Omit),
    RoleSpec::role("img", Role::Image),
    RoleSpec::role("tooltip", Role::Tooltip),
    RoleSpec::role("canvas", Role::Canvas),
    RoleSpec::role("document", Role::Document),
    RoleSpec::role("figure", Role::Figure).container("figure"),
    RoleSpec::role("table", Role::Table).aria_container(),
    RoleSpec::role("search", Role::Search).aria_container(),
    RoleSpec::new("searchbox", AkRole::TextBoxWrapper).pointer(),
    RoleSpec::role("complementary", Role::Complementary).container("aside"),
    RoleSpec::role("blockquote", Role::Blockquote),
    RoleSpec::role("menuitemcheckbox", Role::MenuItemCheckBox)
        .warn_nameless()
        .web_control()
        .pointer(),
    RoleSpec::role("menuitemradio", Role::MenuItemRadio)
        .warn_nameless()
        .web_control()
        .pointer(),
    RoleSpec::role("scrollbar", Role::ScrollBar)
        .warn_nameless()
        .web_control()
        .pointer(),
    RoleSpec::role("spinbutton", Role::SpinButton)
        .warn_nameless()
        .web_control()
        .pointer(),
    RoleSpec::role("tabpanel", Role::TabPanel).aria_container(),
    RoleSpec::role("article", Role::Article).container("article"),
    RoleSpec::role("terminal", Role::Terminal),
    RoleSpec::role("banner", Role::Banner).container("header"),
    RoleSpec::role("form", Role::Form).aria_container(),
    RoleSpec::role("contentinfo", Role::ContentInfo).container("footer"),
    RoleSpec::role("alertdialog", Role::AlertDialog).aria_container(),
    RoleSpec::role("log", Role::Log)
        .live(LiveRegion::Polite)
        .aria_container(),
    RoleSpec::role("feed", Role::Feed).aria_container(),
    // Rune component aliases and less frequent ARIA roles.
    RoleSpec::new("toggle", AkRole::Button).warn_nameless(),
    RoleSpec::new("swatch", AkRole::Button).warn_nameless(),
    RoleSpec::new("sidebar-toggle", AkRole::Button).warn_nameless(),
    RoleSpec::role("segmented", Role::RadioGroup),
    RoleSpec::role("section-header", Role::Heading),
    RoleSpec::role("label", Role::Label),
    RoleSpec::role("paragraph", Role::Paragraph),
    RoleSpec::role("sidebar-list", Role::List),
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
];

const EMPTY_SLOT: u8 = u8::MAX;
const ROLE_INDEX_LEN: usize = 256;

const _: () = assert!(ROLE_INDEX_LEN.is_power_of_two());
const _: () = assert!(ROLES.len() < EMPTY_SLOT as usize);
const _: () = assert!(ROLES.len() * 2 <= ROLE_INDEX_LEN);

const fn str_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

const fn hash_role(bytes: &[u8]) -> usize {
    let mut h: u32 = 0x811c_9dc5;
    let mut i = 0;
    while i < bytes.len() {
        h ^= bytes[i] as u32;
        h = h.wrapping_mul(0x0100_0193);
        i += 1;
    }
    h as usize
}

const fn role_len_bounds() -> (usize, usize) {
    let mut min = usize::MAX;
    let mut max = 0usize;
    let mut i = 0;
    while i < ROLES.len() {
        let len = ROLES[i].name.len();
        if len < min {
            min = len;
        }
        if len > max {
            max = len;
        }
        i += 1;
    }
    (min, max)
}

const fn build_role_index() -> [u8; ROLE_INDEX_LEN] {
    let mut table = [EMPTY_SLOT; ROLE_INDEX_LEN];
    let mask = ROLE_INDEX_LEN - 1;
    let mut i = 0;
    while i < ROLES.len() {
        let name = ROLES[i].name;
        let mut slot = hash_role(name.as_bytes()) & mask;
        loop {
            let existing = table[slot];
            if existing == EMPTY_SLOT {
                table[slot] = i as u8;
                break;
            }
            if str_eq(ROLES[existing as usize].name, name) {
                panic!("duplicate role in ROLES");
            }
            slot = (slot + 1) & mask;
        }
        i += 1;
    }
    table
}

const ROLE_LEN_BOUNDS: (usize, usize) = role_len_bounds();
const ROLE_INDEX: [u8; ROLE_INDEX_LEN] = build_role_index();

/// Index of `role` in `ROLES`, for compile-time and compact `RoleTag` lookup.
#[inline]
pub(crate) const fn index(role: &str) -> Option<u8> {
    let bytes = role.as_bytes();
    if bytes.len() < ROLE_LEN_BOUNDS.0 || bytes.len() > ROLE_LEN_BOUNDS.1 {
        return None;
    }
    let mask = ROLE_INDEX_LEN - 1;
    let mut slot = hash_role(bytes) & mask;
    loop {
        let entry = ROLE_INDEX[slot];
        if entry == EMPTY_SLOT {
            return None;
        }
        if str_eq(ROLES[entry as usize].name, role) {
            return Some(entry);
        }
        slot = (slot + 1) & mask;
    }
}

/// Interns a canonical Rune accessibility role name (exact lowercase WAI-ARIA role or Rune
/// component alias) to its `'static` string for [`El::role`](crate::El::role).
///
/// Performs a zero-allocation `O(1)` lookup in the compile-time table derived from `ROLES`.
/// Returns `None` for unknown or non-canonical (for example mixed-case or padded) strings.
#[inline]
pub const fn intern_role(role: &str) -> Option<&'static str> {
    match index(role) {
        Some(i) => Some(ROLES[i as usize].name),
        None => None,
    }
}

/// The canonical metadata for `role`, if it is a known Rune role.
#[inline]
pub(crate) fn spec(role: &str) -> Option<&'static RoleSpec> {
    index(role).map(|i| &ROLES[i as usize])
}

/// The AccessKit role for `role`, or `None` when the element adds nothing to the tree and its
/// children belong to its parent (`"none"`, `"presentation"`, an unlabelled decorative icon,
/// a plain layout box).
pub(crate) fn map(role: &str, cx: &RoleCtx) -> Option<Role> {
    if cx.input {
        return Some(if cx.secure {
            Role::PasswordInput
        } else if role == "searchbox" {
            Role::SearchInput
        } else if role == "combobox" {
            Role::EditableComboBox
        } else if role == "spinbutton" {
            Role::SpinButton
        } else if cx.multiline {
            Role::MultilineTextInput
        } else {
            Role::TextInput
        });
    }
    match spec(role).map_or(AkRole::Fallback, |s| s.ak) {
        AkRole::Fixed(r) => Some(r),
        AkRole::Button => Some(if cx.default_button {
            Role::DefaultButton
        } else {
            Role::Button
        }),
        AkRole::Icon => (cx.labelled || cx.keyed).then_some(Role::Image),
        AkRole::Separator => {
            (cx.pressable || cx.focusable || cx.labelled || cx.keyed).then_some(Role::Splitter)
        }
        AkRole::TextBoxWrapper => cx.keyed.then_some(Role::Group),
        AkRole::Omit => None,
        AkRole::Group => group(cx),
        AkRole::Fallback => Some(if cx.pressable && cx.focusable {
            Role::Button
        } else {
            group(cx).unwrap_or(Role::Group)
        }),
    }
}

/// A plain box: a dialog when modal, a scroll view when it scrolls, a button when the keyboard
/// can press it, a label when it holds text; kept as a group when an app keyed or labelled it,
/// so drivers can find it by key; otherwise left out, its children joining its parent. A box
/// that only takes a pointer's press (a pane that clears a selection, a scrim that closes a
/// popover) is no button, as a `<div onclick>` isn't: it keeps its press as an action.
fn group(cx: &RoleCtx) -> Option<Role> {
    if cx.modal {
        return Some(Role::Dialog);
    }
    if cx.pressable && cx.focusable {
        return Some(if cx.default_button {
            Role::DefaultButton
        } else {
            Role::Button
        });
    }
    if cx.scrolls {
        return Some(Role::ScrollView);
    }
    if cx.has_text {
        return Some(Role::Label);
    }
    if cx.image && (cx.keyed || cx.labelled) {
        return Some(Role::Image);
    }
    (cx.keyed || cx.labelled).then_some(Role::Group)
}

/// Whether debug builds warn when a focusable element with this role has no accessible name.
#[cfg_attr(not(debug_assertions), allow(dead_code))]
pub(crate) fn warn_nameless(role: &str) -> bool {
    spec(role).is_some_and(|s| s.warn_nameless)
}

/// Default live-region politeness for `role` when `El::live_region` isn't explicitly set.
pub(crate) fn default_live(role: &str) -> Option<LiveRegion> {
    spec(role).and_then(|s| s.default_live)
}

/// The HTML element a landmark, list or role-carrying container stands for in the web DOM mirror
/// and static HTML export.
pub(crate) fn container_tag(role: &str) -> Option<&'static str> {
    spec(role).and_then(|s| s.container_tag)
}

/// The ARIA role a container `div` carries (listbox, dialogs, and table parts).
pub(crate) fn container_aria(role: &str) -> Option<&'static str> {
    spec(role).and_then(|s| s.container_aria)
}

/// The ARIA role a mirrored button carries when Rune's role is a control (a palette's option,
/// a tab, a switch, a checkbox, a radio, a menu item, a tree item).
pub(crate) fn web_control_role(role: &str) -> Option<&'static str> {
    spec(role).and_then(|s| s.web_control_role)
}

/// Roles of controls a press works, which keep the pointer in a web page even without their own
/// handler.
pub(crate) fn takes_pointer(role: &str) -> bool {
    spec(role).is_some_and(|s| s.takes_pointer)
}

/// Per-AccessKit-`Role` traits shared by the native tree, JSON dump, and web focus proxy.
#[derive(Clone, Copy)]
struct AkRoleMeta {
    focus_role: &'static str,
    flags: u8,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<AkRoleMeta>() <= 24);

impl AkRoleMeta {
    const NAMED_FROM_CONTENT: u8 = 1 << 0;
    const SELECTABLE_ITEM: u8 = 1 << 1;
    const LEAF_CONTROL: u8 = 1 << 2;
    const NAMED_BY_ACCESSKIT: u8 = 1 << 3;

    const DEFAULT: Self = Self {
        focus_role: "group",
        flags: 0,
    };

    const fn focus(mut self, role: &'static str) -> Self {
        self.focus_role = role;
        self
    }
    const fn content_name(mut self) -> Self {
        self.flags |= Self::NAMED_FROM_CONTENT;
        self
    }
    const fn selectable(mut self) -> Self {
        self.flags |= Self::SELECTABLE_ITEM;
        self
    }
    const fn leaf(mut self) -> Self {
        self.flags |= Self::LEAF_CONTROL;
        self
    }
    const fn ak_named(mut self) -> Self {
        self.flags |= Self::NAMED_BY_ACCESSKIT;
        self
    }

    #[inline]
    const fn has(self, bit: u8) -> bool {
        (self.flags & bit) != 0
    }
}

const fn ak_meta(role: Role) -> AkRoleMeta {
    const D: AkRoleMeta = AkRoleMeta::DEFAULT;
    match role {
        Role::Button => D.focus("button").leaf().ak_named(),
        Role::DefaultButton => D.focus("button").leaf().content_name(),
        Role::CheckBox => D.focus("checkbox").leaf().ak_named(),
        Role::Switch => D.focus("switch").leaf().content_name(),
        Role::RadioButton => D.focus("radio").leaf().ak_named(),
        Role::Link => D.focus("link").leaf().ak_named(),
        Role::Tab => D.focus("tab").leaf().content_name().selectable(),
        Role::ListBoxOption => D.focus("option").leaf().content_name().selectable(),
        Role::MenuListOption => D.focus("option").selectable(),
        Role::ListItem => D.focus("listitem").content_name().selectable(),
        Role::TreeItem => D.focus("treeitem").content_name().selectable(),
        Role::MenuItem => D.focus("menuitem").leaf().ak_named(),
        Role::MenuItemCheckBox => D.focus("menuitemcheckbox").leaf().content_name(),
        Role::MenuItemRadio => D.focus("menuitemradio").leaf().content_name(),
        Role::Row => D.focus("row").content_name().selectable(),
        Role::GridCell => D.focus("gridcell").content_name().selectable(),
        Role::Cell => D.focus("gridcell").content_name(),
        Role::ColumnHeader | Role::RowHeader | Role::Tooltip | Role::Status | Role::Alert => {
            D.content_name()
        }
        Role::Heading => D.focus("heading").content_name(),
        Role::TextInput
        | Role::MultilineTextInput
        | Role::SearchInput
        | Role::PasswordInput
        | Role::Terminal => D.focus("textbox"),
        Role::Slider => D.focus("slider"),
        Role::SpinButton => D.focus("spinbutton"),
        Role::ScrollBar => D.focus("scrollbar"),
        Role::ComboBox | Role::EditableComboBox => D.focus("combobox"),
        Role::Article => D.focus("article"),
        Role::Feed => D.focus("feed"),
        Role::Log => D.focus("log"),
        Role::Dialog => D.focus("dialog"),
        Role::AlertDialog => D.focus("alertdialog"),
        Role::Region => D.focus("region"),
        Role::Term => D.focus("term"),
        Role::Definition => D.focus("definition"),
        Role::Image => D.focus("img"),
        _ => D,
    }
}

/// Roles whose name AccessKit doesn't take from their descendants' text, but a reader expects
/// to: Rune names them from the text inside when the app gave no label.
pub(crate) fn named_from_content(role: Role) -> bool {
    // Containers (groups, dialogs, toolbars) are named by their label alone: their content is
    // what a reader moves through.
    ak_meta(role).has(AkRoleMeta::NAMED_FROM_CONTENT)
}

/// Roles whose items carry a selected state (UIA SelectionItem, AX selected).
pub(crate) fn selectable_item(role: Role) -> bool {
    ak_meta(role).has(AkRoleMeta::SELECTABLE_ITEM)
}

/// Roles where `El::checked` maps to selection (AccessKit `selected`, ARIA `aria-selected`)
/// rather than a toggle state (`toggled` / `aria-checked`), matching the web mirror's
/// `checked_attr`.
pub(crate) fn checked_as_selected(role: Role) -> bool {
    matches!(role, Role::ListBoxOption | Role::MenuListOption | Role::Tab)
}

/// Controls a reader hears as one thing: Chromium makes the content of a button, checkbox, radio
/// button, switch, tab and option one leaf (ARIA's "children presentational"), and a link's or a
/// menu item's text is its name.
pub(crate) fn leaf_control(role: Role) -> bool {
    ak_meta(role).has(AkRoleMeta::LEAF_CONTROL)
}

/// Roles that take their name from the text inside them through AccessKit itself.
pub(crate) fn named_by_accesskit(role: Role) -> bool {
    ak_meta(role).has(AkRoleMeta::NAMED_BY_ACCESSKIT)
}

/// Container roles that own an ordered set of items (`size_of_set` / ARIA `aria-setsize`),
/// matching Chromium's `ui::IsSetLike` plus `RowGroup` for treegrid row groups. Plain tables,
/// grids and rows are excluded so cell properties never overwrite a row's set size.
pub(crate) fn ordered_set(role: Role) -> bool {
    matches!(
        role,
        Role::Feed
            | Role::Group
            | Role::List
            | Role::ListBox
            | Role::Menu
            | Role::MenuBar
            | Role::RadioGroup
            | Role::RowGroup
            | Role::TabList
            | Role::Tree
            | Role::TreeGrid
    )
}

/// Whether `role` is an ordered-set item inside `container` (`position_in_set` / ARIA
/// `aria-posinset`), matching WAI-ARIA 1.2 and Chromium's `AXNode::IsOrderedSetItem`.
/// Non-item roles such as `Heading`, `Group`, `Splitter`, `GridCell` and `Cell` return
/// `false`; `Row` is an item only inside an ordered-set container, not inside a plain `Grid`
/// or `Table`.
pub(crate) fn ordered_set_item_in(role: Role, container: Role) -> bool {
    match role {
        Role::Article
        | Role::ListItem
        | Role::ListBoxOption
        | Role::MenuListOption
        | Role::MenuItem
        | Role::MenuItemCheckBox
        | Role::MenuItemRadio
        | Role::RadioButton
        | Role::Tab
        | Role::TreeItem => true,
        Role::Row => ordered_set(container),
        _ => false,
    }
}

/// Composite-widget and table item roles that advertise `Action::Click` when an enabled
/// ancestor installs [`El::on_a11y_action`](crate::El::on_a11y_action) and the item has no
/// `on_press` of its own.
pub(crate) fn composite_item(role: Role) -> bool {
    matches!(
        role,
        Role::ListBoxOption
            | Role::MenuListOption
            | Role::TreeItem
            | Role::Row
            | Role::Cell
            | Role::GridCell
            | Role::Tab
            | Role::MenuItem
            | Role::MenuItemCheckBox
            | Role::MenuItemRadio
    )
}

/// Tabular containers (`row_count` / `column_count`, ARIA `aria-rowcount` / `aria-colcount`),
/// matching WAI-ARIA 1.2 and Chromium's `ui::IsTableLike`.
pub(crate) fn table_container(role: Role) -> bool {
    matches!(role, Role::Grid | Role::Table | Role::TreeGrid)
}

/// Non-dialog WAI-ARIA popup roles (`menu`, `listbox`, `tree`, `grid`, `treegrid`): not
/// exposed as `aria-modal`, and when opened as an anchored [`El::modal`](crate::El::modal)
/// keep their trigger and enclosing modal readable (inert to actions) in the accessibility tree.
pub(crate) fn popup_modal(role: Role) -> bool {
    matches!(
        role,
        Role::Menu | Role::ListBox | Role::Tree | Role::Grid | Role::TreeGrid
    )
}

/// The ARIA role a browser's reader knows for an AccessKit role, for the web focus proxy.
pub(crate) fn focus_role(role: Role) -> &'static str {
    ak_meta(role).focus_role
}

/// A stable lower-case name for `role`, for `--tree` and goldens.
pub(crate) fn name(role: Role) -> String {
    let debug = format!("{role:?}");
    let mut out = String::with_capacity(debug.len() + 4);
    for (i, c) in debug.chars().enumerate() {
        if c.is_ascii_uppercase() {
            if i > 0 {
                out.push('-');
            }
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
#[path = "roles_tests.rs"]
mod tests;
