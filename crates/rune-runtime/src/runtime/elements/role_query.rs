//! Accessible role-and-name queries and interaction helpers (`find_by_role`, `find_all_by_role`,
//! `click_by_role`, `focus_by_role`, `accessibility_action_by_role`, and their `*_in` scoped
//! counterparts).

use crate::runtime::semantic::hooks::{
    self as a11y_hooks, Action, ActionData, ActionRequest, Role, TreeId,
};

use super::*;

/// Why a role-and-name lookup on [`Runtime`](crate::Runtime) did not resolve to a single live
/// accessible element.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RoleQueryError {
    /// No live accessible element matched `role` and `name` (within `within`, when scoped).
    NotFound {
        /// Requested role string.
        role: String,
        /// Requested accessible name.
        name: String,
        /// Optional ancestor scope key or key path.
        within: Option<String>,
    },
    /// More than one live accessible element matched `role` and `name`.
    Ambiguous {
        /// Requested role string.
        role: String,
        /// Requested accessible name.
        name: String,
        /// Optional ancestor scope key or key path.
        within: Option<String>,
        /// Human-readable descriptions of every matching candidate (path, optional key, role, and
        /// computed accessible name).
        candidates: Vec<String>,
    },
    /// The uniquely matched element cannot receive keyboard focus.
    NotFocusable {
        /// Requested role string.
        role: String,
        /// Requested accessible name.
        name: String,
        /// Optional ancestor scope key or key path.
        within: Option<String>,
        /// Tree path of the matched element.
        path: String,
    },
}

impl std::fmt::Display for RoleQueryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound { role, name, within: Some(within) } => write!(
                f,
                "no live element with role {role:?} and accessible name {name:?} within {within:?}",
            ),
            Self::NotFound { role, name, within: None } => write!(
                f,
                "no live element with role {role:?} and accessible name {name:?}",
            ),
            Self::Ambiguous { role, name, within: Some(within), candidates } => write!(
                f,
                "ambiguous match for role {role:?} and accessible name {name:?} within {within:?}: matched {} elements: [{}]",
                candidates.len(),
                candidates.join(", "),
            ),
            Self::Ambiguous { role, name, within: None, candidates } => write!(
                f,
                "ambiguous match for role {role:?} and accessible name {name:?}: matched {} elements: [{}]",
                candidates.len(),
                candidates.join(", "),
            ),
            Self::NotFocusable { role, name, within: Some(within), path } => write!(
                f,
                "element {path:?} matching role {role:?} and accessible name {name:?} within {within:?} is not focusable",
            ),
            Self::NotFocusable { role, name, within: None, path } => write!(
                f,
                "element {path:?} matching role {role:?} and accessible name {name:?} is not focusable",
            ),
        }
    }
}

impl std::error::Error for RoleQueryError {}

enum RoleMatch {
    Node {
        index: usize,
        path: String,
        key: Option<String>,
        role: &'static str,
        name: String,
    },
    Link {
        node_index: usize,
        link_index: usize,
        path: String,
        key: Option<String>,
        role: &'static str,
        name: String,
    },
}

impl RoleMatch {
    #[doc(hidden)] pub fn path(&self) -> &str {
        match self {
            Self::Node { path, .. } | Self::Link { path, .. } => path,
        }
    }

    fn describe(&self) -> String {
        let (path, key, role, name) = match self {
            Self::Node { path, key, role, name, .. }
            | Self::Link { path, key, role, name, .. } => {
                (path.as_str(), key.as_deref(), *role, name.as_str())
            }
        };
        match key {
            Some(k) => format!("{path} (key={k:?}, role={role:?}, name={name:?})"),
            None => format!("{path} (role={role:?}, name={name:?})"),
        }
    }
}

fn format_role_selector(within: Option<&str>, role: &str, name: &str) -> String {
    match within {
        Some(scope) => format!("role={role:?} name={name:?} within={scope:?}"),
        None => format!("role={role:?} name={name:?}"),
    }
}

/// Canonical WAI-ARIA role name for an AccessKit [`Role`].
fn canonical_aria_role(role: Role) -> Option<&'static str> {
    Some(match role {
        Role::Button | Role::DefaultButton => "button",
        Role::Link => "link",
        Role::CheckBox => "checkbox",
        Role::Switch => "switch",
        Role::RadioButton => "radio",
        Role::Tab => "tab",
        Role::TabList => "tablist",
        Role::TabPanel => "tabpanel",
        Role::ListBox => "listbox",
        Role::ListBoxOption | Role::MenuListOption => "option",
        Role::List => "list",
        Role::ListItem => "listitem",
        Role::Tree => "tree",
        Role::TreeItem => "treeitem",
        Role::TreeGrid => "treegrid",
        Role::Menu => "menu",
        Role::MenuBar => "menubar",
        Role::MenuItem => "menuitem",
        Role::MenuItemCheckBox => "menuitemcheckbox",
        Role::MenuItemRadio => "menuitemradio",
        Role::Heading => "heading",
        Role::TextInput | Role::MultilineTextInput | Role::PasswordInput => "textbox",
        Role::SearchInput => "searchbox",
        Role::ComboBox | Role::EditableComboBox => "combobox",
        Role::Slider => "slider",
        Role::SpinButton => "spinbutton",
        Role::ScrollBar => "scrollbar",
        Role::ProgressIndicator => "progressbar",
        Role::Meter => "meter",
        Role::Dialog => "dialog",
        Role::AlertDialog => "alertdialog",
        Role::Alert => "alert",
        Role::Status => "status",
        Role::Log => "log",
        Role::Timer => "timer",
        Role::Tooltip => "tooltip",
        Role::Toolbar => "toolbar",
        Role::RadioGroup => "radiogroup",
        Role::Table => "table",
        Role::Grid => "grid",
        Role::Row => "row",
        Role::RowGroup => "rowgroup",
        Role::Cell => "cell",
        Role::GridCell => "gridcell",
        Role::ColumnHeader => "columnheader",
        Role::RowHeader => "rowheader",
        Role::Main => "main",
        Role::Navigation => "navigation",
        Role::Region => "region",
        Role::Banner => "banner",
        Role::ContentInfo => "contentinfo",
        Role::Complementary => "complementary",
        Role::Form => "form",
        Role::Search => "search",
        Role::Article => "article",
        Role::Feed => "feed",
        Role::Figure => "figure",
        Role::Application => "application",
        Role::Document => "document",
        Role::Mark => "mark",
        Role::Note => "note",
        Role::Image => "img",
        Role::Splitter => "separator",
        Role::Group => "group",
        Role::Label => "text",
        Role::ScrollView => "scroll-view",
        Role::Terminal => "terminal",
        _ => return None,
    })
}

/// Whether a live element with raw Rune `raw_role` and resolved AccessKit `resolved` role matches
/// `query` (ASCII case-insensitive). Matches canonical WAI-ARIA role names (for example `"button"`,
/// `"link"`, `"textbox"`), explicit Rune role names (ignoring default `"group"` when promoted to a
/// specific accessible role such as `Role::Button` or `Role::TextInput`), and AccessKit role names.
fn role_matches(raw_role: &str, resolved: Role, query: &str) -> bool {
    let q = query.trim();
    if q.is_empty() {
        return false;
    }
    if canonical_aria_role(resolved).is_some_and(|r| r.eq_ignore_ascii_case(q)) {
        return true;
    }
    if (raw_role != "group" || resolved == Role::Group) && raw_role.eq_ignore_ascii_case(q) {
        return true;
    }
    rune_el::a11y::roles::name(resolved).eq_ignore_ascii_case(q)
}

impl RuntimeCore {
    fn collect_role_matches(
        &self,
        within: Option<&str>,
        role: &str,
        name: &str,
    ) -> Vec<RoleMatch> {
        if role.trim().is_empty() || name.is_empty() {
            return Vec::new();
        }
        let scope = match within {
            Some(key) => match self.live_named(None, key) {
                Some(idx) => Some(idx),
                None => return Vec::new(),
            },
            None => None,
        };
        let view = self.semantic_view();
        let modal_mask = view
            .active_modal()
            .and_then(|_| a11y_hooks::modal_mask(view));
        a11y_hooks::with_accessible_name_lookup(view, |accessible_name| {
            let mut matches = Vec::new();
            for i in self.tree.walk_present() {
                if scope.is_some_and(|s| !self.tree.contains_descendant(s, i)) {
                    continue;
                }
                let n = self.tree.node(i);
                if self.scene_presented_at(i, n.id).is_none()
                    || self.subtree_exiting(i)
                    || self.subtree_unmounted(i)
                    || self.tree.node_is_secure(i)
                    || !a11y_hooks::in_tree_visible(view, i)
                {
                    continue;
                }
                if let Some(mask) = modal_mask.as_ref()
                    && !view.modal_member(i)
                    && !mask.visible(i)
                {
                    continue;
                }
                if let Some(resolved) = a11y_hooks::role(view, i)
                    && role_matches(n.role(), resolved, role)
                    && let Some(acc_name) = accessible_name(i)
                    && acc_name == name
                {
                    matches.push(RoleMatch::Node {
                        index: i,
                        path: n.path.to_string(),
                        key: n.key.as_deref().map(str::to_owned),
                        role: canonical_aria_role(resolved).unwrap_or(n.role()),
                        name: acc_name,
                    });
                }
                if let Some(spec) = n.text().filter(|t| !t.redacted && !t.cold.links.is_empty()) {
                    let drawn = self.drawn_box(i);
                    for (k, l) in spec.cold.links.iter().enumerate() {
                        let resolved = rune_el::a11y::roles::map(
                            l.role,
                            &rune_el::a11y::roles::RoleCtx {
                                pressable: true,
                                focusable: true,
                                input: false,
                                multiline: false,
                                secure: false,
                                scrolls: false,
                                modal: false,
                                default_button: false,
                                labelled: true,
                                keyed: true,
                                has_text: true,
                                image: false,
                            },
                        )
                        .unwrap_or(Role::Link);
                        if !role_matches(l.role, resolved, role) {
                            continue;
                        }
                        let Some(acc_name) = a11y_hooks::inline_link_accessible_name(
                            spec,
                            n.input.as_deref(),
                            l,
                        ) else {
                            continue;
                        };
                        if acc_name != name {
                            continue;
                        }
                        if self.link_boxes_for(i, k, drawn).is_empty() {
                            continue;
                        }
                        matches.push(RoleMatch::Link {
                            node_index: i,
                            link_index: k,
                            path: format!("{}#link-{k}", n.path),
                            key: (!l.id.is_empty()).then(|| l.id.clone()),
                            role: canonical_aria_role(resolved).unwrap_or(l.role),
                            name: acc_name,
                        });
                    }
                }
            }
            matches
        })
    }

    fn resolve_unique_by_role(
        &self,
        within: Option<&str>,
        role: &str,
        name: &str,
    ) -> Result<RoleMatch, RoleQueryError> {
        let mut matches = self.collect_role_matches(within, role, name);
        match matches.len() {
            0 => Err(RoleQueryError::NotFound {
                role: role.to_owned(),
                name: name.to_owned(),
                within: within.map(str::to_owned),
            }),
            1 => Ok(matches.swap_remove(0)),
            _ => Err(RoleQueryError::Ambiguous {
                role: role.to_owned(),
                name: name.to_owned(),
                within: within.map(str::to_owned),
                candidates: matches.iter().map(RoleMatch::describe).collect(),
            }),
        }
    }

    /// All live accessible elements matching `role` and computed accessible `name`, in tree order.
    pub fn find_all_by_role(&self, role: &str, name: &str) -> Vec<ElementInfo> {
        self.find_all_by_role_within(None, role, name)
    }

    /// [`Self::find_all_by_role`] restricted to `within` (a live key or key path) and its
    /// descendants. Returns an empty `Vec` when `within` matches no live element.
    pub fn find_all_by_role_in(&self, within: &str, role: &str, name: &str) -> Vec<ElementInfo> {
        self.find_all_by_role_within(Some(within), role, name)
    }

    fn find_all_by_role_within(
        &self,
        within: Option<&str>,
        role: &str,
        name: &str,
    ) -> Vec<ElementInfo> {
        let matches = self.collect_role_matches(within, role, name);
        if matches.is_empty() {
            return Vec::new();
        }
        let mut by_path: HashMap<String, ElementInfo> = self
            .elements()
            .into_iter()
            .filter(|e| !e.exiting)
            .map(|e| (e.path.clone(), e))
            .collect();
        matches
            .into_iter()
            .filter_map(|m| by_path.remove(m.path()))
            .collect()
    }

    /// The single live accessible element matching `role` and computed accessible `name`, failing
    /// with [`RoleQueryError::NotFound`] or [`RoleQueryError::Ambiguous`] (listing every matched
    /// candidate) otherwise.
    pub fn find_by_role(&self, role: &str, name: &str) -> Result<ElementInfo, RoleQueryError> {
        self.find_by_role_within(None, role, name)
    }

    /// [`Self::find_by_role`] restricted to `within` (a live key or key path) and its descendants.
    pub fn find_by_role_in(
        &self,
        within: &str,
        role: &str,
        name: &str,
    ) -> Result<ElementInfo, RoleQueryError> {
        self.find_by_role_within(Some(within), role, name)
    }

    fn find_by_role_within(
        &self,
        within: Option<&str>,
        role: &str,
        name: &str,
    ) -> Result<ElementInfo, RoleQueryError> {
        let matched = self.resolve_unique_by_role(within, role, name)?;
        self.elements()
            .into_iter()
            .find(|e| !e.exiting && e.path == matched.path())
            .ok_or_else(|| RoleQueryError::NotFound {
                role: role.to_owned(),
                name: name.to_owned(),
                within: within.map(str::to_owned),
            })
    }

    /// Visible click point in view points for the unique live accessible element matching `role`
    /// and computed accessible `name` (optionally scoped to `within`), reusing
    /// [`Self::click_point_in_node`].
    #[doc(hidden)] pub fn find_click_point_by_role(
        &self,
        within: Option<&str>,
        role: &str,
        name: &str,
    ) -> Result<(f32, f32), ClickError> {
        let selector = format_role_selector(within, role, name);
        let matched = match self.resolve_unique_by_role(within, role, name) {
            Ok(m) => m,
            Err(RoleQueryError::Ambiguous { candidates, .. }) => {
                return Err(ClickError::Ambiguous {
                    selector,
                    candidates,
                });
            }
            Err(_) => return Err(ClickError::NotFound { key: selector }),
        };
        match matched {
            RoleMatch::Node { index, .. } => {
                let Some(r) = self
                    .paint
                    .drawn
                    .get(index)
                    .copied()
                    .map(|d| self.offset_xywh_for_presented(index, d))
                else {
                    return Err(ClickError::NotFound { key: selector });
                };
                self.click_point_in_node(&selector, index, r)
            }
            RoleMatch::Link {
                node_index,
                link_index,
                ..
            } => {
                let Some((_, b)) = self
                    .link_boxes_for(node_index, link_index, self.drawn_box(node_index))
                    .into_iter()
                    .next()
                else {
                    return Err(ClickError::NotFound { key: selector });
                };
                self.click_point_in_node(
                    &selector,
                    node_index,
                    [b[0], b[1], b[2] - b[0], b[3] - b[1]],
                )
            }
        }
    }

    /// Queues keyboard focus for the unique live accessible element matching `role` and `name`
    /// (optionally scoped to `within`).
    #[doc(hidden)] pub fn queue_focus_by_role(
        &mut self,
        within: Option<&str>,
        role: &str,
        name: &str,
    ) -> Result<(), RoleQueryError> {
        let matched = self.resolve_unique_by_role(within, role, name)?;
        let (node_index, target_node, path) = match matched {
            RoleMatch::Node { index, path, .. } => (
                index,
                a11y_hooks::element_id(self.tree.node(index).id),
                path,
            ),
            RoleMatch::Link {
                node_index,
                link_index,
                path,
                ..
            } => (
                node_index,
                a11y_hooks::link_id(self.tree.node(node_index).id, link_index),
                path,
            ),
        };
        if !self.can_focus(node_index) || !self.allowed(node_index) {
            return Err(RoleQueryError::NotFocusable {
                role: role.to_owned(),
                name: name.to_owned(),
                within: within.map(str::to_owned),
                path,
            });
        }
        let queued = a11y_hooks::action(
            &mut self.semantic_host(),
            &ActionRequest {
                action: Action::Focus,
                target_tree: TreeId::ROOT,
                target_node,
                data: None,
            },
        );
        if !queued {
            return Err(RoleQueryError::NotFocusable {
                role: role.to_owned(),
                name: name.to_owned(),
                within: within.map(str::to_owned),
                path,
            });
        }
        Ok(())
    }

    /// Queues an AccessKit `action` on the unique live accessible element matching `role` and
    /// computed accessible `name`, returning `Ok(true)` if queued or `Ok(false)` if that element
    /// does not support `action`.
    pub fn accessibility_action_by_role(
        &mut self,
        role: &str,
        name: &str,
        action: Action,
        data: Option<ActionData>,
    ) -> Result<bool, RoleQueryError> {
        self.accessibility_action_by_role_within(None, role, name, action, data)
    }

    /// [`Self::accessibility_action_by_role`] restricted to `within` and its descendants.
    pub fn accessibility_action_by_role_in(
        &mut self,
        within: &str,
        role: &str,
        name: &str,
        action: Action,
        data: Option<ActionData>,
    ) -> Result<bool, RoleQueryError> {
        self.accessibility_action_by_role_within(Some(within), role, name, action, data)
    }

    fn accessibility_action_by_role_within(
        &mut self,
        within: Option<&str>,
        role: &str,
        name: &str,
        action: Action,
        data: Option<ActionData>,
    ) -> Result<bool, RoleQueryError> {
        let matched = self.resolve_unique_by_role(within, role, name)?;
        let target_node = match matched {
            RoleMatch::Node { index, .. } => {
                a11y_hooks::element_id(self.tree.node(index).id)
            }
            RoleMatch::Link {
                node_index,
                link_index,
                ..
            } => a11y_hooks::link_id(self.tree.node(node_index).id, link_index),
        };
        Ok(a11y_hooks::action(
            &mut self.semantic_host(),
            &ActionRequest {
                action,
                target_tree: TreeId::ROOT,
                target_node,
                data,
            },
        ))
    }
}
