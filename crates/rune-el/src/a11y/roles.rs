//! Single source of truth for Rune's accessibility role metadata: AccessKit role mapping,
//! compact `RoleTag` indexing, debug nameless-control warnings, default live-region politeness,
//! web DOM/ARIA mirror projection, and AccessKit role traits.

#[path = "roles/catalog.rs"]
mod catalog;

use crate::a11y::Role;

use crate::LiveRegion;
use catalog::{ROLES_DATA, ROLES_LEN};
#[doc(hidden)] pub use catalog::{AkRole, ROLES, RoleSpec};

/// What an element's role string says, given what else the element is.
#[doc(hidden)] pub struct RoleCtx {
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

#[doc(hidden)] pub const EMPTY_SLOT: u8 = u8::MAX;
#[doc(hidden)] pub const ROLE_INDEX_LEN: usize = 256;
const ROLE_INDEX_MASK: usize = ROLE_INDEX_LEN - 1;

const _: () = assert!(ROLE_INDEX_LEN.is_power_of_two());
const _: () = assert!(ROLES_DATA.len() < EMPTY_SLOT as usize);
const _: () = assert!(ROLES_DATA.len() * 2 <= ROLE_INDEX_LEN);

const fn bytes_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() && a[i] == b[i] {
        i += 1;
    }
    i == a.len()
}

const fn str_eq(a: &str, b: &str) -> bool {
    bytes_eq(a.as_bytes(), b.as_bytes())
}

#[doc(hidden)] pub const fn hash_role(bytes: &[u8]) -> usize {
    let (mut h, mut i) = (0x811c_9dc5u32, 0);
    while i < bytes.len() {
        h = (h ^ bytes[i] as u32).wrapping_mul(0x0100_0193);
        i += 1;
    }
    h as usize
}

const fn role_len_bounds() -> (usize, usize) {
    let (mut min, mut max, mut i) = (usize::MAX, 0usize, 0);
    while i < ROLES_DATA.len() {
        let len = ROLES_DATA[i].name.len();
        min = if len < min { len } else { min };
        max = if len > max { len } else { max };
        i += 1;
    }
    (min, max)
}

const fn build_role_index() -> [u8; ROLE_INDEX_LEN] {
    let (mut table, mut i) = ([EMPTY_SLOT; ROLE_INDEX_LEN], 0);
    while i < ROLES_DATA.len() {
        let name = ROLES_DATA[i].name;
        let mut slot = hash_role(name.as_bytes()) & ROLE_INDEX_MASK;
        loop {
            let existing = table[slot];
            if existing == EMPTY_SLOT {
                table[slot] = i as u8;
                break;
            }
            if str_eq(ROLES_DATA[existing as usize].name, name) {
                panic!("duplicate role in ROLES");
            }
            slot = (slot + 1) & ROLE_INDEX_MASK;
        }
        i += 1;
    }
    table
}

const NO_TAG: u8 = u8::MAX;

/// Relocation-free runtime metadata for one entry in [`ROLES`].
#[derive(Clone, Copy)]
struct PackedRoleMeta {
    ak: AkRole,
    flags: u8,
    container_tag: u8,
}

const _: () = assert!(core::mem::size_of::<PackedRoleMeta>() <= 4);

impl PackedRoleMeta {
    const WARN_NAMELESS: u8 = 1 << 0;
    const TAKES_POINTER: u8 = 1 << 1;
    const CONTAINER_ARIA: u8 = 1 << 2;
    const WEB_CONTROL_ROLE: u8 = 1 << 3;
    const LIVE_MASK: u8 = 0b11 << 4;
    const LIVE_POLITE: u8 = 1 << 4;
    const LIVE_ASSERTIVE: u8 = 2 << 4;
    const LIVE_OFF: u8 = 3 << 4;

    #[inline]
    const fn has(self, bit: u8) -> bool {
        (self.flags & bit) != 0
    }

    #[inline]
    const fn default_live(self) -> Option<LiveRegion> {
        match self.flags & Self::LIVE_MASK {
            Self::LIVE_POLITE => Some(LiveRegion::Polite),
            Self::LIVE_ASSERTIVE => Some(LiveRegion::Assertive),
            Self::LIVE_OFF => Some(LiveRegion::Off),
            _ => None,
        }
    }
}

const fn build_role_names() -> [&'static str; ROLES_LEN] {
    let (mut names, mut i) = ([""; ROLES_LEN], 0);
    while i < ROLES_LEN {
        names[i] = ROLES_DATA[i].name;
        i += 1;
    }
    names
}

const fn total_role_name_len() -> usize {
    let (mut sum, mut i) = (0, 0);
    while i < ROLES_LEN {
        sum += ROLES_DATA[i].name.len();
        i += 1;
    }
    sum
}

const fn pack_pool<const B: usize>(items: &[&str], count: usize) -> [u8; B] {
    let (mut out, mut pos, mut i) = ([0u8; B], 0, 0);
    while i < count {
        let (bytes, mut j) = (items[i].as_bytes(), 0);
        while j < bytes.len() {
            out[pos] = bytes[j];
            pos += 1;
            j += 1;
        }
        i += 1;
    }
    assert!(pos == B, "role string pool length mismatch");
    out
}

const fn pack_offsets<const N: usize>(items: &[&str], count: usize) -> [u16; N] {
    assert!(count + 1 == N, "role string offset count mismatch");
    let (mut out, mut pos, mut i) = ([0u16; N], 0, 0);
    while i < count {
        let (bytes, mut j) = (items[i].as_bytes(), 0);
        assert!(!bytes.is_empty(), "role string entry must be non-empty");
        assert!(pos <= u16::MAX as usize, "role string pool exceeds u16::MAX");
        while j < bytes.len() {
            assert!(bytes[j].is_ascii(), "role string entry must be ASCII");
            j += 1;
        }
        out[i] = pos as u16;
        pos += bytes.len();
        i += 1;
    }
    assert!(pos <= u16::MAX as usize, "role string pool exceeds u16::MAX");
    out[i] = pos as u16;
    out
}

const fn pool_bytes(pool: &'static [u8], offs: &[u16], idx: usize) -> &'static [u8] {
    pool.split_at(offs[idx + 1] as usize).0.split_at(offs[idx] as usize).1
}

const fn pool_str(pool: &'static [u8], offs: &[u16], idx: usize) -> &'static str {
    match core::str::from_utf8(pool_bytes(pool, offs, idx)) {
        Ok(s) => s,
        Err(_) => panic!("role string pool is verified ASCII at compile time"),
    }
}

const fn find_tag(tags: &[&str], count: usize, needle: &str) -> Option<usize> {
    let mut i = 0;
    while i < count {
        if str_eq(tags[i], needle) {
            return Some(i);
        }
        i += 1;
    }
    None
}

const fn collect_container_tags() -> ([&'static str; ROLES_LEN], usize, usize) {
    let (mut tags, mut count, mut bytes, mut i) = ([""; ROLES_LEN], 0, 0, 0);
    while i < ROLES_LEN {
        if let Some(tag) = ROLES_DATA[i].container_tag {
            if find_tag(&tags, count, tag).is_none() {
                assert!(count < NO_TAG as usize, "container tag count exceeds u8 sentinel");
                tags[count] = tag;
                count += 1;
                bytes += tag.len();
            }
        }
        i += 1;
    }
    (tags, count, bytes)
}

const fn build_role_meta(tags: &[&str], tag_count: usize) -> [PackedRoleMeta; ROLES_LEN] {
    let mut out = [PackedRoleMeta { ak: AkRole::Fallback, flags: 0, container_tag: NO_TAG }; ROLES_LEN];
    let mut i = 0;
    while i < ROLES_LEN {
        let r = &ROLES_DATA[i];
        let mut flags = match r.default_live {
            None => 0,
            Some(LiveRegion::Polite) => PackedRoleMeta::LIVE_POLITE,
            Some(LiveRegion::Assertive) => PackedRoleMeta::LIVE_ASSERTIVE,
            Some(LiveRegion::Off) => PackedRoleMeta::LIVE_OFF,
        };
        if r.warn_nameless {
            flags |= PackedRoleMeta::WARN_NAMELESS;
        }
        if r.takes_pointer {
            flags |= PackedRoleMeta::TAKES_POINTER;
        }
        if let Some(aria) = r.container_aria {
            assert!(str_eq(aria, r.name), "container_aria must match role name");
            flags |= PackedRoleMeta::CONTAINER_ARIA;
        }
        if let Some(ctrl) = r.web_control_role {
            assert!(str_eq(ctrl, r.name), "web_control_role must match role name");
            flags |= PackedRoleMeta::WEB_CONTROL_ROLE;
        }
        let container_tag = match r.container_tag {
            Some(tag) => match find_tag(tags, tag_count, tag) {
                Some(idx) => idx as u8,
                None => panic!("container tag missing from collected tag table"),
            },
            None => NO_TAG,
        };
        out[i] = PackedRoleMeta { ak: r.ak, flags, container_tag };
        i += 1;
    }
    out
}

const ROLE_LEN_BOUNDS: (usize, usize) = role_len_bounds();
// Compile-time-only sources; never referenced at runtime.
const RAW_ROLE_NAMES: [&str; ROLES_LEN] = build_role_names();
const RAW_TAGS: ([&str; ROLES_LEN], usize, usize) = collect_container_tags();
const TAG_COUNT: usize = RAW_TAGS.1;
const TAG_POOL_LEN: usize = RAW_TAGS.2;
const ROLE_NAME_POOL_LEN: usize = total_role_name_len();
// `const` backing slices (promoted to `.rodata`) keep `index` and `intern_role` usable as
// `const fn` with zero dynamic relocations.
const ROLE_NAME_POOL_DATA: [u8; ROLE_NAME_POOL_LEN] = pack_pool(&RAW_ROLE_NAMES, ROLES_LEN);
const ROLE_NAME_POOL: &[u8] = &ROLE_NAME_POOL_DATA;
const ROLE_NAME_OFFS_DATA: [u16; ROLES_LEN + 1] = pack_offsets(&RAW_ROLE_NAMES, ROLES_LEN);
const ROLE_NAME_OFFS: &[u16] = &ROLE_NAME_OFFS_DATA;
static TAG_POOL: [u8; TAG_POOL_LEN] = pack_pool(&RAW_TAGS.0, TAG_COUNT);
static TAG_OFFS: [u16; TAG_COUNT + 1] = pack_offsets(&RAW_TAGS.0, TAG_COUNT);
static ROLE_META: [PackedRoleMeta; ROLES_LEN] = build_role_meta(&RAW_TAGS.0, TAG_COUNT);
#[doc(hidden)] pub const ROLE_INDEX: [u8; ROLE_INDEX_LEN] = build_role_index();

const _: () = {
    let mut i = 0;
    while i < ROLES_LEN {
        assert!(
            bytes_eq(pool_bytes(ROLE_NAME_POOL, ROLE_NAME_OFFS, i), ROLES_DATA[i].name.as_bytes()),
            "packed role name pool entry mismatch",
        );
        i += 1;
    }
};

/// Index of `role` in `ROLES`, for compile-time and compact `RoleTag` lookup.
///
/// Outlined so runtime callers share one `ROLE_INDEX` / `ROLE_NAME_POOL` / `ROLE_NAME_OFFS` copy
/// inside `rune-el` instead of promoting duplicates into every caller CGU; `const` callers still
/// fold at compile time.
#[inline(never)]
#[doc(hidden)] pub const fn index(role: &str) -> Option<u8> {
    let bytes = role.as_bytes();
    if bytes.len() < ROLE_LEN_BOUNDS.0 || bytes.len() > ROLE_LEN_BOUNDS.1 {
        return None;
    }
    let mut slot = hash_role(bytes) & ROLE_INDEX_MASK;
    loop {
        let entry = ROLE_INDEX[slot];
        if entry == EMPTY_SLOT {
            return None;
        }
        if bytes_eq(pool_bytes(ROLE_NAME_POOL, ROLE_NAME_OFFS, entry as usize), bytes) {
            return Some(entry);
        }
        slot = (slot + 1) & ROLE_INDEX_MASK;
    }
}

/// Interns a canonical Rune accessibility role name (exact lowercase WAI-ARIA role or Rune
/// component alias) to its `'static` string for [`El::role`](crate::El::role).
///
/// Performs a zero-allocation `O(1)` lookup in the compile-time table derived from `ROLES`.
/// Returns `None` for unknown or non-canonical (for example mixed-case or padded) strings.
#[inline(never)]
pub const fn intern_role(role: &str) -> Option<&'static str> {
    match index(role) {
        Some(i) => Some(pool_str(ROLE_NAME_POOL, ROLE_NAME_OFFS, i as usize)),
        None => None,
    }
}

/// Canonical role string for a `ROLES` index, read from the packed `.rodata` pool.
#[inline(never)]
pub(crate) fn name_at(idx: u8) -> Option<&'static str> {
    let i = usize::from(idx);
    if i >= ROLES_LEN {
        return None;
    }
    Some(pool_str(ROLE_NAME_POOL, ROLE_NAME_OFFS, i))
}

#[inline]
fn meta_at(idx: u8) -> Option<PackedRoleMeta> {
    ROLE_META.get(usize::from(idx)).copied()
}

#[inline]
fn meta(role: &str) -> Option<PackedRoleMeta> {
    meta_at(index(role)?)
}

fn role_name_if(role: &str, flag: u8) -> Option<&'static str> {
    let idx = index(role)?;
    if meta_at(idx)?.has(flag) {
        return name_at(idx);
    }
    None
}

/// AccessKit mapping strategy for `role`, read from the packed `ROLE_META` table.
pub(crate) fn ak_role(role: &str) -> Option<AkRole> {
    meta(role).map(|m| m.ak)
}

/// The canonical metadata for `role`, if it is a known Rune role.
#[inline(never)]
#[doc(hidden)] pub fn spec(role: &str) -> Option<&'static RoleSpec> {
    index(role).and_then(|i| ROLES.get(usize::from(i)))
}

/// The AccessKit role for `role`, or `None` when the element adds nothing to the tree and its
/// children belong to its parent (`"none"`, `"presentation"`, an unlabelled decorative icon,
/// a plain layout box).
#[doc(hidden)] pub fn map(role: &str, cx: &RoleCtx) -> Option<Role> {
    match ak_role(role).unwrap_or(AkRole::Fallback) {
        _ if cx.input => Some(match role {
            _ if cx.secure => Role::PasswordInput,
            "searchbox" => Role::SearchInput,
            "combobox" => Role::EditableComboBox,
            "spinbutton" => Role::SpinButton,
            _ if cx.multiline => Role::MultilineTextInput,
            _ => Role::TextInput,
        }),
        AkRole::Fixed(r) => Some(r),
        AkRole::Button => Some(button(cx)),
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
        return Some(button(cx));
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

/// A button, promoted to the default button when `cx.default_button` is set.
fn button(cx: &RoleCtx) -> Role {
    if cx.default_button {
        Role::DefaultButton
    } else {
        Role::Button
    }
}

/// Whether debug builds warn when a focusable element with this role has no accessible name.
#[cfg_attr(not(debug_assertions), allow(dead_code))]
#[doc(hidden)] pub fn warn_nameless(role: &str) -> bool {
    meta(role).is_some_and(|m| m.has(PackedRoleMeta::WARN_NAMELESS))
}

/// Default live-region politeness for `role` when `El::live_region` isn't explicitly set.
#[doc(hidden)] pub fn default_live(role: &str) -> Option<LiveRegion> {
    meta(role).and_then(PackedRoleMeta::default_live)
}

/// The HTML element a landmark, list or role-carrying container stands for in the web DOM mirror
/// and static HTML export.
#[doc(hidden)] pub fn container_tag(role: &str) -> Option<&'static str> {
    let tag = meta(role)?.container_tag;
    if tag == NO_TAG {
        return None;
    }
    Some(pool_str(&TAG_POOL, &TAG_OFFS, usize::from(tag)))
}

/// The ARIA role a container `div` carries (listbox, dialogs, and table parts).
#[doc(hidden)] pub fn container_aria(role: &str) -> Option<&'static str> {
    role_name_if(role, PackedRoleMeta::CONTAINER_ARIA)
}

/// The ARIA role a mirrored button carries when Rune's role is a control (a palette's option,
/// a tab, a switch, a checkbox, a radio, a menu item, a tree item).
#[doc(hidden)] pub fn web_control_role(role: &str) -> Option<&'static str> {
    role_name_if(role, PackedRoleMeta::WEB_CONTROL_ROLE)
}

/// Roles of controls a press works, which keep the pointer in a web page even without their own
/// handler.
#[doc(hidden)] pub fn takes_pointer(role: &str) -> bool {
    meta(role).is_some_and(|m| m.has(PackedRoleMeta::TAKES_POINTER))
}

/// Per-AccessKit-`Role` traits shared by the native tree, JSON dump, and web focus proxy.
#[derive(Clone, Copy)]
struct AkRoleMeta {
    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    focus_role: &'static str,
    flags: u8,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<AkRoleMeta>() <= 24);

impl AkRoleMeta {
    const NAMED_FROM_CONTENT: u8 = 1 << 0;
    const SELECTABLE_ITEM: u8 = 1 << 1;
    const LEAF_CONTROL: u8 = 1 << 2;
    const NAMED_BY_BRIDGE: u8 = 1 << 3;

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
        self.flags |= Self::NAMED_BY_BRIDGE;
        self
    }

    #[inline]
    const fn has(self, bit: u8) -> bool {
        (self.flags & bit) != 0
    }
}

const fn ak_meta(role: Role) -> AkRoleMeta {
    const D: AkRoleMeta = AkRoleMeta {
        focus_role: "group",
        flags: 0,
    };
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
        Role::Cell => D.focus("cell").content_name(),
        Role::ColumnHeader => D.focus("columnheader").content_name(),
        Role::RowHeader => D.focus("rowheader").content_name(),
        Role::Tooltip | Role::Status | Role::Alert => D.content_name(),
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
        Role::Application => D.focus("application"),
        Role::ListBox => D.focus("listbox"),
        Role::Menu => D.focus("menu"),
        Role::MenuBar => D.focus("menubar"),
        Role::Tree => D.focus("tree"),
        Role::TabList => D.focus("tablist"),
        Role::TabPanel => D.focus("tabpanel"),
        Role::RadioGroup => D.focus("radiogroup"),
        Role::Toolbar => D.focus("toolbar"),
        Role::Grid => D.focus("grid"),
        Role::TreeGrid => D.focus("treegrid"),
        Role::Document => D.focus("document"),
        Role::Region => D.focus("region"),
        Role::Mark => D.focus("mark"),
        Role::Term => D.focus("term"),
        Role::Definition => D.focus("definition"),
        Role::Image => D.focus("img"),
        _ => D,
    }
}

/// Roles whose name AccessKit doesn't take from their descendants' text, but a reader expects
/// to: Rune names them from the text inside when the app gave no label.
#[doc(hidden)] pub fn named_from_content(role: Role) -> bool {
    // Containers (groups, dialogs, toolbars) are named by their label alone: their content is
    // what a reader moves through.
    ak_meta(role).has(AkRoleMeta::NAMED_FROM_CONTENT)
}

/// Roles whose items carry a selected state (UIA SelectionItem, AX selected).
#[doc(hidden)] pub fn selectable_item(role: Role) -> bool {
    ak_meta(role).has(AkRoleMeta::SELECTABLE_ITEM)
}

/// Roles where `El::checked` maps to selection (AccessKit `selected`, ARIA `aria-selected`)
/// rather than a toggle state (`toggled` / `aria-checked`), matching the web mirror's
/// `checked_attr`.
#[doc(hidden)] pub fn checked_as_selected(role: Role) -> bool {
    matches!(role, Role::ListBoxOption | Role::MenuListOption | Role::Tab)
}

/// Controls a reader hears as one thing: Chromium makes the content of a button, checkbox, radio
/// button, switch, tab and option one leaf (ARIA's "children presentational"), and a link's or a
/// menu item's text is its name.
#[doc(hidden)] pub fn leaf_control(role: Role) -> bool {
    ak_meta(role).has(AkRoleMeta::LEAF_CONTROL)
}

/// Roles that take their name from the text inside them through AccessKit itself.
#[doc(hidden)] pub fn named_by_bridge(role: Role) -> bool {
    ak_meta(role).has(AkRoleMeta::NAMED_BY_BRIDGE)
}

/// Container roles that own an ordered set of items (`size_of_set` / ARIA `aria-setsize`),
/// matching Chromium's `ui::IsSetLike` plus `RowGroup` for treegrid row groups. Plain tables,
/// grids and rows are excluded so cell properties never overwrite a row's set size.
#[doc(hidden)] pub fn ordered_set(role: Role) -> bool {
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
#[doc(hidden)] pub fn ordered_set_item_in(role: Role, container: Role) -> bool {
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
#[doc(hidden)] pub fn composite_item(role: Role) -> bool {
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
#[doc(hidden)] pub fn table_container(role: Role) -> bool {
    matches!(role, Role::Grid | Role::Table | Role::TreeGrid)
}

/// Non-dialog WAI-ARIA popup roles (`menu`, `listbox`, `tree`, `grid`, `treegrid`): not
/// exposed as `aria-modal`, and when opened as an anchored [`El::modal`](crate::El::modal)
/// keep their trigger and enclosing modal readable (inert to actions) in the accessibility tree.
#[doc(hidden)] pub fn popup_modal(role: Role) -> bool {
    matches!(
        role,
        Role::Menu | Role::ListBox | Role::Tree | Role::Grid | Role::TreeGrid
    )
}

/// The ARIA role a browser's reader knows for an AccessKit role, for the web focus proxy.
#[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub fn focus_role(role: Role) -> &'static str {
    ak_meta(role).focus_role
}

/// A stable lower-case name for `role`, for `--tree` and goldens.
#[doc(hidden)] pub fn name(role: Role) -> String {
    let debug = format!("{role:?}");
    let mut out = String::with_capacity(debug.len() + 4);
    for (i, c) in debug.chars().enumerate() {
        if i > 0 && c.is_ascii_uppercase() {
            out.push('-');
        }
        out.push(c.to_ascii_lowercase());
    }
    out
}
