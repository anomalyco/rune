//! Accessibility audit over a laid-out Rune frame (WCAG 2.2 AA structural and optional contrast
//! checks), sharing [`computed_name`] and [`visible_descendant_text`] with `a11y/dump.rs`.

use std::fmt;

use rune_a11y::{Action as Ak, Node as AkNode, NodeId as AkId, Role};

use crate::runtime::semantic::SemanticView;
use crate::runtime::{HashMap, HashSet};

use super::dump::{computed_name, visible_descendant_text};
use super::node::{in_tree_visible, role as node_role};
use super::roles;
use super::text;
use super::tree::{
    ANNOUNCER, LINE_CLASS, LINES_BOX_CLASS, ROOT, TOOLTIP, accessibility_tree, split_id, sub_link,
};

#[doc(hidden)] pub mod contrast;

/// Accessibility audit rule checked by [`Runtime::a11y_audit`](crate::Runtime::a11y_audit) and
/// [`Runtime::a11y_audit_with`](crate::Runtime::a11y_audit_with).
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum A11yAuditRule {
    /// Interactive control role with no computed accessible name (WCAG 4.1.2).
    UnnamedControl,
    /// Focusable node with a non-interactive role, or interactive control role that cannot take focus.
    FocusRoleMismatch,
    /// Enabled visible focusable or pressable hit box smaller than the minimum target size (WCAG 2.5.8).
    SmallTarget,
    /// Visible `Image` node in the accessibility tree with no computed accessible name (WCAG 1.1.1).
    UnnamedImage,
    /// Control whose explicit `.label()` does not start with its visible text (WCAG 2.5.3).
    LabelInNameMismatch,
    /// Duplicate computed accessible names among focusable siblings in a list or toolbar.
    DuplicateSiblingName,
    /// Text contrast below threshold against the composited solid fill behind it (WCAG 1.4.3, opt-in).
    LowTextContrast,
}

impl A11yAuditRule {
    const fn bit(self) -> u8 {
        match self {
            Self::UnnamedControl => 1 << 0,
            Self::FocusRoleMismatch => 1 << 1,
            Self::SmallTarget => 1 << 2,
            Self::UnnamedImage => 1 << 3,
            Self::LabelInNameMismatch => 1 << 4,
            Self::DuplicateSiblingName => 1 << 5,
            Self::LowTextContrast => 1 << 6,
        }
    }

    /// Stable kebab-case rule slug used in JSON-RPC responses and `rune inspect a11y-audit`.
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UnnamedControl => "unnamed-control",
            Self::FocusRoleMismatch => "focus-role-mismatch",
            Self::SmallTarget => "small-target",
            Self::UnnamedImage => "unnamed-image",
            Self::LabelInNameMismatch => "label-in-name-mismatch",
            Self::DuplicateSiblingName => "duplicate-sibling-name",
            Self::LowTextContrast => "low-text-contrast",
        }
    }

    /// Parses a kebab-case rule slug returned by [`Self::as_str`].
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "unnamed-control" => Some(Self::UnnamedControl),
            "focus-role-mismatch" => Some(Self::FocusRoleMismatch),
            "small-target" => Some(Self::SmallTarget),
            "unnamed-image" => Some(Self::UnnamedImage),
            "label-in-name-mismatch" => Some(Self::LabelInNameMismatch),
            "duplicate-sibling-name" => Some(Self::DuplicateSiblingName),
            "low-text-contrast" => Some(Self::LowTextContrast),
            _ => None,
        }
    }
}

impl fmt::Display for A11yAuditRule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

const DEFAULT_RULES: u8 = A11yAuditRule::UnnamedControl.bit()
    | A11yAuditRule::FocusRoleMismatch.bit()
    | A11yAuditRule::SmallTarget.bit()
    | A11yAuditRule::UnnamedImage.bit()
    | A11yAuditRule::LabelInNameMismatch.bit()
    | A11yAuditRule::DuplicateSiblingName.bit();

const ALL_RULES: u8 = DEFAULT_RULES | A11yAuditRule::LowTextContrast.bit();

/// One accessibility problem reported by [`Runtime::a11y_audit`](crate::Runtime::a11y_audit).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct A11yIssue {
    /// Authored element key (`El::key`), when the offending node has one.
    pub key: Option<String>,
    /// Canonical lowercase AccessKit role name (for example `"button"`, `"image"`, `"label"`).
    pub role: String,
    /// The audit rule that fired.
    pub rule: A11yAuditRule,
    /// Human-readable explanation of the failure.
    pub detail: String,
}

/// Configuration for [`Runtime::a11y_audit_with`](crate::Runtime::a11y_audit_with).
///
/// [`A11yAuditOptions::new`] / [`Default::default`] enables the structural rules
/// (`UnnamedControl`, `FocusRoleMismatch`, `SmallTarget`, `UnnamedImage`, `LabelInNameMismatch`,
/// and `DuplicateSiblingName`) with a `24.0` pt minimum target size (WCAG 2.5.8). Text contrast
/// checking (`LowTextContrast`) is opt-in via [`Self::with_contrast`] or [`Self::all`].
#[derive(Clone, Debug, PartialEq)]
pub struct A11yAuditOptions {
    rules: u8,
    #[doc(hidden)] pub min_target_size: f32,
    min_text_contrast: f32,
    min_large_text_contrast: f32,
    allowed_keys: Vec<String>,
}

impl Default for A11yAuditOptions {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl A11yAuditOptions {
    /// Default options: structural rules 1–6 enabled, `LowTextContrast` disabled, `24.0` pt
    /// minimum target size, and WCAG AA `4.5:1` / `3.0:1` contrast thresholds.
    #[inline]
    pub fn new() -> Self {
        Self {
            rules: DEFAULT_RULES,
            min_target_size: 24.0,
            min_text_contrast: 4.5,
            min_large_text_contrast: 3.0,
            allowed_keys: Vec::new(),
        }
    }

    /// Enables every audit rule, including opt-in [`A11yAuditRule::LowTextContrast`].
    #[inline]
    pub fn all() -> Self {
        Self { rules: ALL_RULES, ..Self::new() }
    }

    /// Enables `rule`.
    #[inline]
    pub fn enable(mut self, rule: A11yAuditRule) -> Self {
        self.rules |= rule.bit();
        self
    }

    /// Disables `rule`.
    #[inline]
    pub fn disable(mut self, rule: A11yAuditRule) -> Self {
        self.rules &= !rule.bit();
        self
    }

    /// Returns whether `rule` is enabled.
    #[inline]
    pub const fn is_enabled(&self, rule: A11yAuditRule) -> bool {
        (self.rules & rule.bit()) != 0
    }

    /// Suppresses issues reported on the element keyed `key`.
    #[inline]
    pub fn allow_key(mut self, key: impl Into<String>) -> Self {
        self.allowed_keys.push(key.into());
        self
    }

    /// Sets the minimum hit target width and height in logical points (default `24.0`).
    #[inline]
    pub fn min_target_size(mut self, pt: f32) -> Self {
        if pt.is_finite() && pt >= 0.0 {
            self.min_target_size = pt;
        }
        self
    }

    /// Enables or disables [`A11yAuditRule::LowTextContrast`].
    #[inline]
    pub fn with_contrast(self, enabled: bool) -> Self {
        if enabled {
            self.enable(A11yAuditRule::LowTextContrast)
        } else {
            self.disable(A11yAuditRule::LowTextContrast)
        }
    }

    #[inline]
    fn allows_key(&self, key: Option<&str>) -> bool {
        key.is_some_and(|k| self.allowed_keys.iter().any(|allowed| allowed == k))
    }
}

/// Runs the accessibility audit over `view` with `options`.
#[doc(hidden)] pub fn audit(view: SemanticView<'_>, options: &A11yAuditOptions) -> Vec<A11yIssue> {
    audit_inner(view, options, false)
}

/// Runs the accessibility audit for `--inspect-socket`, optionally redacting `detail` on secure
/// nodes and their descendants under `PrivacyPolicy::Strict`.
#[cfg_attr(
    any(
        target_arch = "wasm32",
        not(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))
    ),
    allow(dead_code)
)]
#[doc(hidden)] pub fn audit_redacted(
    view: SemanticView<'_>,
    options: &A11yAuditOptions,
    redact_secure: bool,
) -> Vec<A11yIssue> {
    audit_inner(view, options, redact_secure)
}

struct AuditCx<'a> {
    #[doc(hidden)] pub view: SemanticView<'a>,
    options: &'a A11yAuditOptions,
    redact_secure: bool,
    secure_ids: Option<HashSet<u64>>,
    modal_active: bool,
    ak_map: HashMap<u64, &'a AkNode>,
    active_descendants: HashSet<u64>,
    controlled_composite: HashSet<u64>,
    checked_rt_targets: HashSet<usize>,
    #[doc(hidden)] pub issues: Vec<A11yIssue>,
}

fn audit_inner(
    view: SemanticView<'_>,
    options: &A11yAuditOptions,
    redact_secure: bool,
) -> Vec<A11yIssue> {
    let update = accessibility_tree(view);
    let ak_map: HashMap<u64, &AkNode> = update.nodes.iter().map(|(id, n)| (id.0, n)).collect();
    let mut active_descendants = HashSet::default();
    let mut controlled_composite = HashSet::default();
    for (_, n) in &update.nodes {
        if let Some(ad) = n.active_descendant() {
            active_descendants.insert(ad.0);
        }
        if matches!(n.role(), Role::ComboBox | Role::EditableComboBox) {
            for &c in n.controls() {
                controlled_composite.insert(c.0);
            }
        }
    }
    let secure_ids = redact_secure.then(|| {
        let mut ids = HashSet::default();
        for &(id, _) in &update.nodes {
            if id == ROOT || id == TOOLTIP || id == ANNOUNCER {
                continue;
            }
            let (nid, _) = split_id(id);
            if view.index_of_id(nid).is_some_and(|i| view.node_is_secure(i)) {
                ids.insert(id.0);
            }
        }
        ids
    });
    let root = update.tree.as_ref().map_or(ROOT, |t| t.root);
    let mut cx = AuditCx {
        view,
        options,
        redact_secure,
        secure_ids,
        modal_active: view.active_modal().is_some(),
        ak_map,
        active_descendants,
        controlled_composite,
        checked_rt_targets: HashSet::default(),
        issues: Vec::new(),
    };
    cx.walk_ak(root, false, false);
    if options.is_enabled(A11yAuditRule::SmallTarget) {
        cx.audit_unkeyed_pressables();
    }
    if options.is_enabled(A11yAuditRule::LowTextContrast) {
        cx.audit_text_contrast();
    }
    cx.issues
}

impl AuditCx<'_> {
    fn rt_index(&self, id: AkId) -> Option<(usize, u64)> {
        if id == ROOT || id == TOOLTIP || id == ANNOUNCER {
            return None;
        }
        let (nid, sub) = split_id(id);
        self.view.index_of_id(nid).map(|i| (i, sub))
    }

    fn is_secure_node(&self, rt: Option<usize>, ancestor_secure: bool) -> bool {
        ancestor_secure || rt.is_some_and(|i| self.view.node_is_secure(i))
    }

    fn push_issue(
        &mut self,
        key: Option<String>,
        role: String,
        rule: A11yAuditRule,
        detail: String,
        in_secure: bool,
    ) {
        if self.options.allows_key(key.as_deref()) {
            return;
        }
        let detail = if self.redact_secure && in_secure {
            format!("{} (redacted)", rule.as_str())
        } else {
            detail
        };
        self.issues.push(A11yIssue { key, role, rule, detail });
    }

    fn composite_manages_items(&self, id: AkId, n: &AkNode) -> bool {
        if n.active_descendant().is_some() {
            return true;
        }
        if !is_composite_container(n.role()) {
            return false;
        }
        n.supports_action(Ak::Focus)
            || self.controlled_composite.contains(&id.0)
            || self.subtree_has_active_descendant(n)
    }

    fn subtree_has_active_descendant(&self, n: &AkNode) -> bool {
        for &cid in n.children() {
            if self.active_descendants.contains(&cid.0) {
                return true;
            }
            if let Some(&child) = self.ak_map.get(&cid.0)
                && matches!(child.role(), Role::GenericContainer | Role::Group | Role::RowGroup)
                && self.subtree_has_active_descendant(child)
            {
                return true;
            }
        }
        false
    }

    fn walk_ak(&mut self, id: AkId, in_composite: bool, ancestor_secure: bool) {
        let Some(&n) = self.ak_map.get(&id.0) else { return };
        if n.role() == Role::TextRun
            || matches!(n.class_name(), Some(LINES_BOX_CLASS | LINE_CLASS))
        {
            return;
        }
        let rt_info = self.rt_index(id);
        let rt_own = rt_info.and_then(|(i, sub)| (sub == 0).then_some(i));
        let rt_host = rt_info.map(|(i, _)| i);
        let in_secure = self.is_secure_node(rt_host, ancestor_secure);
        let modal_inert = self.modal_active
            && rt_host.is_some_and(|i| !self.view.modal_member(i));
        let synthetic = id == ROOT || id == TOOLTIP || id == ANNOUNCER;
        let child_in_composite = in_composite || self.composite_manages_items(id, n);

        if !synthetic && !modal_inert && !n.is_hidden() {
            self.check_ak_node(id, n, rt_own, in_composite, in_secure);
            if self.options.is_enabled(A11yAuditRule::DuplicateSiblingName)
                && is_sibling_dedup_container(n.role())
            {
                self.check_duplicate_siblings(n, child_in_composite, in_secure);
            }
        }

        for &child in n.children() {
            self.walk_ak(child, child_in_composite, in_secure);
        }
    }

    fn check_ak_node(
        &mut self,
        id: AkId,
        n: &AkNode,
        rt_own: Option<usize>,
        in_composite: bool,
        in_secure: bool,
    ) {
        let role = n.role();
        let role_name = roles::name(role);
        let key = n.author_id().map(str::to_owned);
        let inline_link = sub_link(split_id(id).1).is_some();
        let is_caret_host = rt_own.is_some_and(|i| {
            let rn = &self.view.nodes()[i];
            self.view.is_caret_browsing_node(rn) || self.view.is_caret_row_stops_host(rn)
        });

        // 1. UnnamedControl
        if self.options.is_enabled(A11yAuditRule::UnnamedControl) && is_control_role(role) {
            let name = computed_name(&self.ak_map, n, None);
            if name.as_deref().is_none_or(|s| s.trim().is_empty()) {
                self.push_issue(
                    key.clone(),
                    role_name.clone(),
                    A11yAuditRule::UnnamedControl,
                    format!("{role_name} has no accessible name"),
                    in_secure,
                );
            }
        }

        // 2. FocusRoleMismatch
        if self.options.is_enabled(A11yAuditRule::FocusRoleMismatch) {
            let focusable = n.supports_action(Ak::Focus);
            if focusable && !is_allowed_focus_role(role) {
                let caret_or_link_host = is_caret_host
                    || rt_own.is_some_and(|i| {
                        role == Role::Label
                            && self.view.nodes()[i]
                                .text_spec()
                                .is_some_and(|t| !t.cold.links.is_empty())
                    });
                if !caret_or_link_host {
                    self.push_issue(
                        key.clone(),
                        role_name.clone(),
                        A11yAuditRule::FocusRoleMismatch,
                        format!("focusable element has non-interactive role {role_name:?}"),
                        in_secure,
                    );
                }
            } else if !focusable && is_control_role(role) && !n.is_disabled() {
                let desktop_click_exempt = !self.view.web_focus()
                    && n.supports_action(Ak::Click)
                    && matches!(role, Role::Button | Role::DefaultButton | Role::Link);
                let active_desc_exempt = self.active_descendants.contains(&id.0)
                    || (in_composite && roles::composite_item(role));
                if !desktop_click_exempt && !active_desc_exempt {
                    self.push_issue(
                        key.clone(),
                        role_name.clone(),
                        A11yAuditRule::FocusRoleMismatch,
                        format!("interactive {role_name} is not focusable"),
                        in_secure,
                    );
                }
            }
        }

        // 3. SmallTarget (AccessKit interactive nodes)
        if self.options.is_enabled(A11yAuditRule::SmallTarget) {
            if let Some(i) = rt_own {
                self.checked_rt_targets.insert(i);
            }
            let interactive = n.supports_action(Ak::Focus) || n.supports_action(Ak::Click);
            let inline_link_host = role == Role::Label
                && !n.supports_action(Ak::Click)
                && rt_own.is_some_and(|i| {
                    self.view.nodes()[i]
                        .text_spec()
                        .is_some_and(|t| !t.cold.links.is_empty())
                });
            if interactive
                && !n.is_disabled()
                && !inline_link
                && !inline_link_host
                && !is_caret_host
                && let Some(b) = n.bounds()
            {
                let w = b.width() as f32;
                let h = b.height() as f32;
                let min = self.options.min_target_size;
                if w > 0.0 && h > 0.0 && (w < min || h < min) {
                    self.push_issue(
                        key.clone(),
                        role_name.clone(),
                        A11yAuditRule::SmallTarget,
                        format!("hit target {w:.1}x{h:.1} pt is smaller than {min:.0}x{min:.0} pt"),
                        in_secure,
                    );
                }
            }
        }

        // 4. UnnamedImage
        if self.options.is_enabled(A11yAuditRule::UnnamedImage) && role == Role::Image {
            let name = computed_name(&self.ak_map, n, None);
            if name.as_deref().is_none_or(|s| s.trim().is_empty()) {
                self.push_issue(
                    key.clone(),
                    role_name.clone(),
                    A11yAuditRule::UnnamedImage,
                    "image has no accessible name".into(),
                    in_secure,
                );
            }
        }

        // 5. LabelInNameMismatch (WCAG 2.5.3) — interactive controls only, never containers.
        if self.options.is_enabled(A11yAuditRule::LabelInNameMismatch)
            && is_control_role(role)
            && !inline_link
            && let Some(i) = rt_own
            && let Some(explicit_label) = self.view.nodes()[i]
                .label
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            let visible = visible_descendant_text(&self.ak_map, n, self.secure_ids.as_ref())
                .or_else(|| visible_runtime_text(self.view, i));
            if let Some(vis) = visible.as_deref().map(str::trim)
                && vis.chars().any(char::is_alphanumeric)
            {
                let norm_label = normalize_words(explicit_label);
                let norm_vis = normalize_words(vis);
                if !norm_label.starts_with(&norm_vis) {
                    self.push_issue(
                        key,
                        role_name,
                        A11yAuditRule::LabelInNameMismatch,
                        format!("label {explicit_label:?} does not start with visible text {vis:?}"),
                        in_secure,
                    );
                }
            }
        }
    }

    fn check_duplicate_siblings(&mut self, container: &AkNode, in_composite: bool, ancestor_secure: bool) {
        let mut seen: HashSet<String> = HashSet::default();
        let is_toolbar = container.role() == Role::Toolbar;
        for &cid in container.children() {
            let Some(&child) = self.ak_map.get(&cid.0) else { continue };
            if child.is_hidden() || child.is_disabled() {
                continue;
            }
            let rt_host = self.rt_index(cid).map(|(i, _)| i);
            if self.modal_active && rt_host.is_some_and(|i| !self.view.modal_member(i)) {
                continue;
            }
            let eligible = child.supports_action(Ak::Focus)
                || (in_composite && roles::composite_item(child.role()))
                || (is_toolbar
                    && child.supports_action(Ak::Click)
                    && is_control_role(child.role()));
            if !eligible {
                continue;
            }
            let Some(raw_name) = computed_name(&self.ak_map, child, self.secure_ids.as_ref()) else { continue };
            let norm = normalize_words(&raw_name);
            if norm.is_empty() {
                continue;
            }
            if !seen.insert(norm) {
                let in_secure = self.is_secure_node(rt_host, ancestor_secure);
                self.push_issue(
                    child.author_id().map(str::to_owned),
                    roles::name(child.role()),
                    A11yAuditRule::DuplicateSiblingName,
                    format!(
                        "duplicate sibling name {:?} inside {}",
                        raw_name.trim(),
                        roles::name(container.role())
                    ),
                    in_secure,
                );
            }
        }
    }

    fn audit_unkeyed_pressables(&mut self) {
        let nodes = self.view.nodes();
        let drawn = self.view.drawn();
        let min = self.options.min_target_size;
        for (i, n) in nodes.iter().enumerate() {
            if self.checked_rt_targets.contains(&i) {
                continue;
            }
            if n.handlers.get().is_none_or(|h| h.on_press.is_none()) {
                continue;
            }
            if n.inert()
                || self.view.node_disabled(i)
                || self.view.node_press_disabled(i)
                || !in_tree_visible(self.view, i)
                || (self.modal_active && !self.view.modal_member(i))
            {
                continue;
            }
            let Some(&r) = drawn.get(i) else { continue };
            let w = r[2] - r[0];
            let h = r[3] - r[1];
            if w > 0.0 && h > 0.0 && (w < min || h < min) {
                let role_name = node_role(self.view, i)
                    .map_or_else(|| n.role().to_owned(), roles::name);
                self.push_issue(
                    n.key.as_deref().map(str::to_owned),
                    role_name,
                    A11yAuditRule::SmallTarget,
                    format!("hit target {w:.1}x{h:.1} pt is smaller than {min:.0}x{min:.0} pt"),
                    self.view.node_is_secure(i),
                );
            }
        }
    }

}

fn visible_runtime_text(view: SemanticView<'_>, i: usize) -> Option<String> {
    let nodes = view.nodes();
    let n = &nodes[i];
    if n.input.is_none()
        && let Some(spec) = n.text_spec()
        && !spec.redacted
    {
        let s = text::spoken_text(spec);
        let t = s.trim();
        if !t.is_empty() {
            return Some(t.to_owned());
        }
    }
    let mut out = String::new();
    let mut j = i + 1;
    let mut inside = vec![i];
    let mut skip: Option<usize> = None;
    while j < nodes.len() {
        let Some(p) = nodes[j].parent() else { break };
        while inside.last().is_some_and(|&a| a != p) {
            inside.pop();
        }
        if inside.is_empty() {
            break;
        }
        inside.push(j);
        if skip.is_some_and(|s| inside.contains(&s)) {
            j += 1;
            continue;
        }
        skip = None;
        let child = &nodes[j];
        if child.hidden()
            || child.a11y.hidden
            || child.role() == "list-marker"
            || child.vis.opacity <= 0.01
            || child.is_secure()
        {
            skip = Some(j);
        } else if child.input.is_none()
            && let Some(spec) = child.text_spec()
            && !spec.redacted
        {
            let s = text::spoken_text(spec);
            let t = s.trim();
            if !t.is_empty() {
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str(t);
            }
        }
        j += 1;
    }
    (!out.is_empty()).then_some(out)
}

fn normalize_words(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for word in s.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        for c in word.chars() {
            for lc in c.to_lowercase() {
                out.push(lc);
            }
        }
    }
    out
}

fn is_control_role(role: Role) -> bool {
    matches!(
        role,
        Role::Button
            | Role::DefaultButton
            | Role::Link
            | Role::CheckBox
            | Role::Switch
            | Role::RadioButton
            | Role::TextInput
            | Role::MultilineTextInput
            | Role::SearchInput
            | Role::PasswordInput
            | Role::Tab
            | Role::MenuItem
            | Role::MenuItemCheckBox
            | Role::MenuItemRadio
            | Role::ListBoxOption
            | Role::MenuListOption
            | Role::TreeItem
            | Role::Slider
            | Role::SpinButton
            | Role::ComboBox
            | Role::EditableComboBox
    )
}

fn is_composite_container(role: Role) -> bool {
    matches!(
        role,
        Role::ListBox
            | Role::Menu
            | Role::MenuBar
            | Role::TabList
            | Role::Tree
            | Role::TreeGrid
            | Role::Grid
            | Role::RadioGroup
            | Role::ComboBox
            | Role::EditableComboBox
    )
}

fn is_allowed_focus_role(role: Role) -> bool {
    is_control_role(role)
        || is_composite_container(role)
        || matches!(
            role,
            Role::Window
                | Role::Document
                | Role::ScrollView
                | Role::Dialog
                | Role::AlertDialog
                | Role::Toolbar
                | Role::Splitter
                | Role::ScrollBar
                | Role::Terminal
                | Role::Table
                | Role::Row
                | Role::Cell
                | Role::GridCell
                | Role::ColumnHeader
                | Role::RowHeader
                | Role::ListItem
        )
}

fn is_sibling_dedup_container(role: Role) -> bool {
    matches!(
        role,
        Role::List
            | Role::ListBox
            | Role::Menu
            | Role::MenuBar
            | Role::TabList
            | Role::Toolbar
            | Role::Tree
            | Role::RadioGroup
    )
}