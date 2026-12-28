//! iOS accessibility (`UIAccessibility` for VoiceOver, Switch Control, and Voice Control).
//!
//! Pure cross-platform conversion from Rune's `rune_a11y::TreeUpdate` into UIKit-ready
//! [`IosElement`] descriptors, semantic [`IosTraits`], action-request synthesis, live-region
//! announcements, and 100 ms scroll-throttled sync (`a11y::android::throttle`). Compiles on
//! every host target so unit tests verify every role, trait, action, announcement, focus move,
//! and coordinate transform without Xcode or an iOS Simulator.
//!
//! The UIKit Objective-C bridge lives in `platform/ios/accessibility.rs`.
#![cfg_attr(not(any(all(feature = "accessibility", target_os = "ios"), test)), allow(dead_code))]

use std::time::Duration;

use rune_a11y::{Action, ActionRequest, Affine, AriaCurrent, Node, NodeId, Rect, Role, Toggled};

use crate::a11y::AccessibilityLink;
use crate::a11y::android::throttle::{self, Effect, Event, State};
use crate::a11y::roles;
use crate::a11y::tree::{LINE_CLASS, LINES_BOX_CLASS};
use crate::machine::{Attempt, Seq};
use crate::runtime::RuntimeCore;
use crate::time::Instant;

#[doc(hidden)] pub mod tree;

#[doc(hidden)] pub use tree::{IosGroup, IosTreeState};

/// `UIAccessibilityScrollDirectionRight` (three-finger swipe right -> reveals left content).
#[doc(hidden)] pub const UI_ACCESSIBILITY_SCROLL_DIRECTION_RIGHT: isize = 1;
/// `UIAccessibilityScrollDirectionLeft` (three-finger swipe left -> reveals right content).
#[doc(hidden)] pub const UI_ACCESSIBILITY_SCROLL_DIRECTION_LEFT: isize = 2;
/// `UIAccessibilityScrollDirectionUp` (three-finger swipe up -> reveals lower content).
#[doc(hidden)] pub const UI_ACCESSIBILITY_SCROLL_DIRECTION_UP: isize = 3;
/// `UIAccessibilityScrollDirectionDown` (three-finger swipe down -> reveals upper content).
#[doc(hidden)] pub const UI_ACCESSIBILITY_SCROLL_DIRECTION_DOWN: isize = 4;
/// `UIAccessibilityScrollDirectionNext` (advance one page).
#[doc(hidden)] pub const UI_ACCESSIBILITY_SCROLL_DIRECTION_NEXT: isize = 5;
/// `UIAccessibilityScrollDirectionPrevious` (retreat one page).
#[doc(hidden)] pub const UI_ACCESSIBILITY_SCROLL_DIRECTION_PREVIOUS: isize = 6;

/// Semantic UIKit `UIAccessibilityTraits` bitmask mapped to live `UIAccessibilityTrait*` globals
/// inside `platform/ios/accessibility.rs`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[doc(hidden)] pub struct IosTraits(#[doc(hidden)] pub u32);

impl IosTraits {
    #[doc(hidden)] pub const NONE: Self = Self(0);
    #[doc(hidden)] pub const BUTTON: Self = Self(1 << 0);
    #[doc(hidden)] pub const LINK: Self = Self(1 << 1);
    #[doc(hidden)] pub const IMAGE: Self = Self(1 << 2);
    #[doc(hidden)] pub const SELECTED: Self = Self(1 << 3);
    #[doc(hidden)] pub const STATIC_TEXT: Self = Self(1 << 4);
    #[doc(hidden)] pub const NOT_ENABLED: Self = Self(1 << 5);
    #[doc(hidden)] pub const UPDATES_FREQUENTLY: Self = Self(1 << 6);
    #[doc(hidden)] pub const SEARCH_FIELD: Self = Self(1 << 7);
    #[doc(hidden)] pub const ADJUSTABLE: Self = Self(1 << 8);
    #[doc(hidden)] pub const HEADER: Self = Self(1 << 9);
    #[doc(hidden)] pub const TAB_BAR: Self = Self(1 << 10);
    #[doc(hidden)] pub const ALLOWS_DIRECT_INTERACTION: Self = Self(1 << 11);
    /// Text-entry field surfaced to UIKit via `RuneTextAccessibilityElement` (`UIKeyInput` /
    /// `UITextInputTraits`) because UIKit exposes no public text-field trait bit.
    #[doc(hidden)] pub const TEXT_ENTRY: Self = Self(1 << 12);
    /// Secure/password text field (`isSecureTextEntry == YES` on `RuneTextAccessibilityElement`).
    #[doc(hidden)] pub const SECURE_TEXT_FIELD: Self = Self(1 << 13);

    #[inline]
    #[doc(hidden)] pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    #[inline]
    #[doc(hidden)] pub fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }

    #[inline]
    #[doc(hidden)] pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
}

/// Element frame in `RuneView`'s logical point coordinate space (`accessibilityFrameInContainerSpace`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[doc(hidden)] pub struct IosFrame {
    #[doc(hidden)] pub x: f64,
    #[doc(hidden)] pub y: f64,
    #[doc(hidden)] pub width: f64,
    #[doc(hidden)] pub height: f64,
}

impl IosFrame {
    #[inline]
    #[doc(hidden)] pub fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        let x = if x.is_finite() { x } else { 0.0 };
        let y = if y.is_finite() { y } else { 0.0 };
        let width = if width.is_finite() && width > 0.0 { width } else { 0.0 };
        let height = if height.is_finite() && height > 0.0 { height } else { 0.0 };
        Self { x, y, width, height }
    }

    #[inline]
    #[doc(hidden)] pub fn is_empty(self) -> bool {
        self.width <= 0.0 || self.height <= 0.0
    }

    /// Returns the intersection of `self` and `other`, or an empty frame when disjoint.
    #[inline]
    #[doc(hidden)] pub fn intersect(self, other: Self) -> Self {
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = (self.x + self.width).min(other.x + other.width);
        let y1 = (self.y + self.height).min(other.y + other.height);
        Self::new(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0))
    }

    /// True when `(x, y)` lies inside this non-empty frame (`[x, x + width) × [y, y + height)`).
    #[inline]
    #[doc(hidden)] pub fn contains(self, x: f64, y: f64) -> bool {
        !self.is_empty() && x.is_finite() && y.is_finite()
            && x >= self.x && x < self.x + self.width
            && y >= self.y && y < self.y + self.height
    }

    /// Translates this view-local point frame into screen point coordinates given `view_origin`.
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn to_screen_rect(self, view_origin_in_screen: (f64, f64)) -> Self {
        let ox = if view_origin_in_screen.0.is_finite() { view_origin_in_screen.0 } else { 0.0 };
        let oy = if view_origin_in_screen.1.is_finite() { view_origin_in_screen.1 } else { 0.0 };
        Self::new(self.x + ox, self.y + oy, self.width, self.height)
    }
}

/// One VoiceOver Actions-rotor / Switch Control custom action (`UIAccessibilityCustomAction`).
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct IosCustomAction {
    #[doc(hidden)] pub id: i32,
    #[doc(hidden)] pub name: String,
}

/// Flattened, UIKit-ready descriptor for one `UIAccessibilityElement` inside `RuneView`.
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub struct IosElement {
    #[doc(hidden)] pub node_id: NodeId,
    #[doc(hidden)] pub role: Role,
    /// Stable identifier (`author_id` / Rune element key) for Accessibility Inspector & UI tests.
    #[doc(hidden)] pub identifier: Option<String>,
    /// Primary spoken label (`accessibilityLabel`), kept clean for Voice Control matching.
    #[doc(hidden)] pub label: Option<String>,
    /// Current state/value (`accessibilityValue`).
    #[doc(hidden)] pub value: Option<String>,
    /// Secondary help/description (`accessibilityHint`).
    #[doc(hidden)] pub hint: Option<String>,
    /// Speakable names for Voice Control (`accessibilityUserInputLabels`).
    #[doc(hidden)] pub user_input_labels: Vec<String>,
    /// Semantic UIKit traits (`accessibilityTraits`).
    #[doc(hidden)] pub traits: IosTraits,
    /// Logical point frame relative to `RuneView` (`accessibilityFrameInContainerSpace`).
    #[doc(hidden)] pub frame: IosFrame,
    /// Whether `accessibilityActivate` dispatches an action on this element.
    #[doc(hidden)] pub activatable: bool,
    /// Whether `accessibilityIncrement` / `accessibilityDecrement` are supported.
    #[doc(hidden)] pub adjustable: bool,
    /// Whether this element is an active, editable text input (neither disabled nor read-only).
    #[doc(hidden)] pub editable: bool,
    /// Custom actions exposed to VoiceOver's Actions rotor and Switch Control.
    #[doc(hidden)] pub custom_actions: Vec<IosCustomAction>,
    /// Nearest enclosing scrollable container node, for three-finger `accessibilityScroll:`.
    #[doc(hidden)] pub scroll_container: Option<NodeId>,
    /// Supported scroll axes of `scroll_container`: `(vertical, horizontal)`.
    #[doc(hidden)] pub scroll_axes: (bool, bool),
    /// Whether this element sits inside an active modal dialog.
    #[doc(hidden)] pub in_modal: bool,
    /// Whether this element currently holds Rune focus.
    #[doc(hidden)] pub focused: bool,
}

/// UIKit `UIAccessibilityPostNotification` event emitted after applying an AccessKit tree update.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum IosNotification {
    /// `UIAccessibilityAnnouncementNotification` with spoken text (`Tx::announce` or live regions).
    Announcement(String),
    /// `UIAccessibilityLayoutChangedNotification`, optionally moving focus to `focus`.
    LayoutChanged { focus: Option<NodeId> },
    /// `UIAccessibilityScreenChangedNotification` (modal open/close), optionally moving focus.
    ScreenChanged { focus: Option<NodeId> },
}

/// Result of applying one `TreeUpdate` to [`IosTreeState`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct IosUpdateOutcome {
    /// True when the exported `IosElement` list changed and UIKit's cached array must rebuild.
    #[doc(hidden)] pub changed: bool,
    /// Ordered notifications to post after releasing all mutable borrows of `RuneView`.
    #[doc(hidden)] pub notifications: Vec<IosNotification>,
}

/// Outcome of a frame, immediate-query, or wake sync turn on [`IosAdapter`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct IosSyncOutcome {
    /// True when `elements()` changed and `RuneView` should refresh its `UIAccessibilityElement`s.
    #[doc(hidden)] pub changed: bool,
    /// Notifications to post to `UIAccessibilityPostNotification` after releasing host borrows.
    #[doc(hidden)] pub notifications: Vec<IosNotification>,
    /// Delayed scroll-throttle flush to schedule on the main queue when held during active scroll.
    #[doc(hidden)] pub wake_after: Option<(Attempt, Duration)>,
}

/// Maps UIKit's `UIAccessibilityScrollDirection` to Rune's AccessKit scroll action.
///
/// On iOS, a three-finger swipe **up** reveals content further **down** (`Action::ScrollDown`),
/// swipe **down** reveals content further **up** (`Action::ScrollUp`), swipe **left** reveals
/// content to the **right** (`Action::ScrollRight`), and swipe **right** reveals content to the
/// **left** (`Action::ScrollLeft`).
#[doc(hidden)] pub fn scroll_direction_to_action(
    raw_direction: isize,
    can_scroll_y: bool,
    can_scroll_x: bool,
) -> Option<Action> {
    match raw_direction {
        UI_ACCESSIBILITY_SCROLL_DIRECTION_UP if can_scroll_y => Some(Action::ScrollDown),
        UI_ACCESSIBILITY_SCROLL_DIRECTION_DOWN if can_scroll_y => Some(Action::ScrollUp),
        UI_ACCESSIBILITY_SCROLL_DIRECTION_LEFT if can_scroll_x => Some(Action::ScrollRight),
        UI_ACCESSIBILITY_SCROLL_DIRECTION_RIGHT if can_scroll_x => Some(Action::ScrollLeft),
        UI_ACCESSIBILITY_SCROLL_DIRECTION_NEXT => {
            if can_scroll_y {
                Some(Action::ScrollDown)
            } else if can_scroll_x {
                Some(Action::ScrollRight)
            } else {
                None
            }
        }
        UI_ACCESSIBILITY_SCROLL_DIRECTION_PREVIOUS => {
            if can_scroll_y {
                Some(Action::ScrollUp)
            } else if can_scroll_x {
                Some(Action::ScrollLeft)
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Per-view iOS accessibility adapter uniting [`AccessibilityLink`], [`IosTreeState`], and the
/// shared 100 ms scroll-pacing state machine (`a11y::android::throttle`).
struct IosCommitTarget<'a> {
    #[doc(hidden)] pub tree: &'a mut IosTreeState,
    outcome: &'a mut IosUpdateOutcome,
    #[doc(hidden)] pub zoom: f32,
}

impl crate::a11y::tree::TreeCommitTarget for IosCommitTarget<'_> {
    fn commit_full(
        &mut self,
        shared: &mut rune_a11y::SharedA11yTree,
        apply_reset: &mut dyn FnMut(&mut rune_a11y::A11yTree),
        _apply_diff: &mut dyn FnMut(&mut rune_a11y::A11yTree, &mut dyn rune_a11y::BridgeChangeHandler),
    ) {
        apply_reset(&mut shared.write());
        *self.outcome = self.tree.sync_shared(shared.clone(), self.zoom);
    }

    fn commit_delta(
        &mut self,
        shared: &mut rune_a11y::SharedA11yTree,
        apply: &mut dyn FnMut(&mut rune_a11y::A11yTree, &mut dyn rune_a11y::BridgeChangeHandler),
    ) {
        *self.outcome = self.tree.apply_shared_delta(shared, self.zoom, apply);
    }
}

#[doc(hidden)] pub struct IosAdapter {
    #[doc(hidden)] pub link: AccessibilityLink,
    #[doc(hidden)] pub tree: IosTreeState,
    throttle: State,
    seq: Seq,
    active: bool,
}

impl IosAdapter {
    #[doc(hidden)] pub fn new(wake: crate::Waker) -> Self {
        Self {
            link: AccessibilityLink::with_wake(wake),
            tree: IosTreeState::default(),
            throttle: State::default(),
            seq: Seq::default(),
            active: false,
        }
    }

    #[doc(hidden)] pub fn activate(&mut self) {
        if !self.active {
            self.active = true;
            self.link.activate();
        }
    }

    #[doc(hidden)] pub fn deactivate(&mut self) {
        if self.active {
            self.active = false;
            self.link.deactivate();
            self.tree.clear();
            self.reset_throttle();
        }
    }

    #[inline]
    #[doc(hidden)] pub fn is_active(&self) -> bool {
        self.active
    }

    #[doc(hidden)] pub fn request_settings_refresh(&self) {
        self.link.notify_settings_changed();
    }

    #[doc(hidden)] pub fn queue_action(&self, request: ActionRequest) {
        self.link.queue_action(request);
    }

    #[doc(hidden)] pub fn receive(&mut self, rt: &mut RuntimeCore, name: &str) -> bool {
        self.link.receive(rt, name)
    }

    /// Synchronously activates (if needed), drains pending requests, and builds the initial or
    /// current element list immediately when UIKit queries `accessibilityElements`.
    #[doc(hidden)] pub fn sync_immediate(&mut self, rt: &mut RuntimeCore, name: &str) -> IosSyncOutcome {
        self.activate();
        let _ = self.link.receive(rt, name);
        let mut outcome = IosUpdateOutcome::default();
        let mut commit = IosCommitTarget {
            tree: &mut self.tree,
            outcome: &mut outcome,
            zoom: rt.zoom(),
        };
        if !self.link.sync_in_place(rt, &mut commit) {
            let Some(resynced) = self.tree.resync_zoom(rt.zoom()) else {
                return IosSyncOutcome::default();
            };
            outcome = resynced;
        }
        IosSyncOutcome {
            changed: outcome.changed,
            notifications: outcome.notifications,
            wake_after: None,
        }
    }

    /// Runs scroll-paced tree synchronization at the end of a UI frame.
    #[doc(hidden)] pub fn sync_on_frame(&mut self, rt: &mut RuntimeCore, now: Instant) -> IosSyncOutcome {
        if !self.active {
            return IosSyncOutcome::default();
        }
        let scrolling = rt.a11y_scroll_active();
        self.apply_throttle(rt, Event::Frame { now, scrolling })
    }

    /// Runs a scheduled scroll-pacing flush wake for `attempt`.
    #[doc(hidden)] pub fn sync_on_wake(
        &mut self,
        rt: &mut RuntimeCore,
        attempt: Attempt,
        now: Instant,
    ) -> IosSyncOutcome {
        if !self.active {
            return IosSyncOutcome::default();
        }
        let scrolling = rt.a11y_scroll_active();
        self.apply_throttle(rt, Event::Wake { attempt, now, scrolling })
    }

    /// Drops any pending scroll-hold timer (on background, detach, or shutdown).
    #[doc(hidden)] pub fn reset_throttle(&mut self) {
        let _ = throttle::step(&mut self.seq, &mut self.throttle, Event::Reset);
    }

    fn apply_throttle(&mut self, rt: &mut RuntimeCore, event: Event) -> IosSyncOutcome {
        let mut out = IosSyncOutcome::default();
        for effect in throttle::step(&mut self.seq, &mut self.throttle, event) {
            match effect {
                Effect::SyncNow => {
                    let mut applied = IosUpdateOutcome::default();
                    let mut commit = IosCommitTarget {
                        tree: &mut self.tree,
                        outcome: &mut applied,
                        zoom: rt.zoom(),
                    };
                    if self.link.sync_in_place(rt, &mut commit) {
                        out.changed |= applied.changed;
                        out.notifications.extend(applied.notifications);
                    } else if let Some(resynced) = self.tree.resync_zoom(rt.zoom()) {
                        out.changed |= resynced.changed;
                        out.notifications.extend(resynced.notifications);
                    }
                }
                Effect::WakeAfter { attempt, delay } => {
                    out.wake_after = Some((attempt, delay));
                }
            }
        }
        out
    }

    #[inline]
    #[doc(hidden)] pub fn elements(&self) -> &[IosElement] {
        self.tree.elements()
    }

    #[inline]
    #[doc(hidden)] pub fn groups(&self) -> &[IosGroup] {
        self.tree.groups()
    }

    #[inline]
    #[doc(hidden)] pub fn element_by_node(&self, id: NodeId) -> Option<&IosElement> {
        self.tree.element_by_node(id)
    }

    /// Returns the topmost visible accessibility element at `(x, y)` in `RuneView` logical points.
    #[inline]
    #[doc(hidden)] pub fn hit_test(&self, x: f64, y: f64) -> Option<NodeId> {
        self.tree.hit_test(x, y)
    }

    #[inline]
    #[doc(hidden)] pub fn has_modal(&self) -> bool {
        self.tree.has_modal()
    }

    #[inline]
    #[doc(hidden)] pub fn activate_action(&self, id: NodeId) -> Option<ActionRequest> {
        self.tree.activate_request(id)
    }

    #[inline]
    #[doc(hidden)] pub fn increment_action(&self, id: NodeId) -> Option<ActionRequest> {
        self.tree.increment_request(id)
    }

    #[inline]
    #[doc(hidden)] pub fn decrement_action(&self, id: NodeId) -> Option<ActionRequest> {
        self.tree.decrement_request(id)
    }

    #[inline]
    #[doc(hidden)] pub fn custom_action(&self, id: NodeId, action_id: i32) -> Option<ActionRequest> {
        self.tree.custom_action_request(id, action_id)
    }

    #[inline]
    #[doc(hidden)] pub fn focus_actions(&self, id: NodeId) -> Vec<ActionRequest> {
        self.tree.focus_requests(id)
    }

    #[inline]
    #[doc(hidden)] pub fn scroll_action(
        &self,
        target: Option<NodeId>,
        raw_direction: isize,
    ) -> Option<ActionRequest> {
        self.tree.scroll_request(target, raw_direction)
    }
}

/// Maps an AccessKit [`Node`]'s role and states to semantic [`IosTraits`].
#[doc(hidden)] pub fn traits_for_node(node: &Node) -> IosTraits {
    let mut traits = match node.role() {
        Role::Button
        | Role::DefaultButton
        | Role::CheckBox
        | Role::Switch
        | Role::RadioButton
        | Role::Tab
        | Role::ListBoxOption
        | Role::MenuListOption
        | Role::MenuItem
        | Role::MenuItemCheckBox
        | Role::MenuItemRadio
        | Role::ComboBox
        | Role::ColorWell => IosTraits::BUTTON,
        Role::Link => IosTraits::LINK,
        Role::Image | Role::Canvas | Role::SvgRoot | Role::Figure => IosTraits::IMAGE,
        Role::Heading | Role::ColumnHeader | Role::RowHeader => IosTraits::HEADER,
        Role::SearchInput => IosTraits::TEXT_ENTRY.union(IosTraits::SEARCH_FIELD),
        Role::PasswordInput => IosTraits::TEXT_ENTRY.union(IosTraits::SECURE_TEXT_FIELD),
        Role::TextInput
        | Role::MultilineTextInput
        | Role::EmailInput
        | Role::NumberInput
        | Role::PhoneNumberInput
        | Role::UrlInput
        | Role::EditableComboBox => IosTraits::TEXT_ENTRY,
        Role::TabList => IosTraits::TAB_BAR,
        Role::ProgressIndicator | Role::Meter | Role::Timer => {
            IosTraits::STATIC_TEXT.union(IosTraits::UPDATES_FREQUENTLY)
        }
        Role::Label
        | Role::Code
        | Role::Mark
        | Role::Note
        | Role::Paragraph
        | Role::Blockquote
        | Role::Tooltip
        | Role::Status
        | Role::Alert
        | Role::Log => IosTraits::STATIC_TEXT,
        Role::Terminal => IosTraits::ALLOWS_DIRECT_INTERACTION,
        Role::ListItem | Role::TreeItem | Role::Row | Role::Cell | Role::GridCell => {
            if node.supports_action(Action::Click) {
                IosTraits::BUTTON
            } else {
                IosTraits::NONE
            }
        }
        _ => {
            if node.supports_action(Action::Click) && !is_text_input(node.role()) {
                IosTraits::BUTTON
            } else {
                IosTraits::NONE
            }
        }
    };

    let disabled = node.is_disabled();
    if disabled {
        traits.insert(IosTraits::NOT_ENABLED);
    }
    if !disabled
        && (node.supports_action(Action::Increment) || node.supports_action(Action::Decrement))
    {
        traits.insert(IosTraits::ADJUSTABLE);
    }
    if node.is_selected() == Some(true)
        || node.aria_current().is_some_and(|c| c != AriaCurrent::False)
        || (node.toggled() == Some(Toggled::True) && node.role() != Role::Switch)
    {
        traits.insert(IosTraits::SELECTED);
    }
    if node.is_busy() {
        traits.insert(IosTraits::UPDATES_FREQUENTLY);
    }
    traits
}

fn resolve_value(node: &Node, label: Option<&str>) -> Option<String> {
    let role = node.role();
    if role == Role::PasswordInput {
        return None;
    }
    if role == Role::Label {
        if node.label().is_some_and(non_blank)
            && let Some(v) = node.value().filter(|s| non_blank(s))
            && Some(v) != label
        {
            return Some(v.to_owned());
        }
        return None;
    }
    if let Some(v) = node.value().filter(|s| !s.is_empty())
        && (is_text_input(role) || Some(v) != label)
    {
        return Some(v.to_owned());
    }
    if let Some(toggled) = node.toggled() {
        let s = match (role, toggled) {
            (Role::CheckBox | Role::MenuItemCheckBox, Toggled::True) => Some("checked"),
            (Role::CheckBox | Role::MenuItemCheckBox, Toggled::False) => Some("unchecked"),
            (Role::CheckBox | Role::MenuItemCheckBox, Toggled::Mixed) => Some("mixed"),
            (Role::Switch | Role::Button | Role::DefaultButton, Toggled::True) => Some("on"),
            (Role::Switch | Role::Button | Role::DefaultButton, Toggled::False) => Some("off"),
            (Role::Switch | Role::Button | Role::DefaultButton, Toggled::Mixed) => Some("mixed"),
            _ => None,
        };
        if let Some(s) = s {
            return Some(s.to_owned());
        }
    }
    if let Some(num) = node.numeric_value().filter(|v| v.is_finite()) {
        if matches!(role, Role::ProgressIndicator | Role::Meter)
            && let (Some(min), Some(max)) = (node.min_numeric_value(), node.max_numeric_value())
            && max > min
        {
            let pct = (((num - min) / (max - min)) * 100.0).clamp(0.0, 100.0).round() as i64;
            return Some(format!("{pct}%"));
        }
        return Some(format_number(num));
    }
    if let Some(expanded) = node.is_expanded() {
        return Some(if expanded { "expanded" } else { "collapsed" }.to_owned());
    }
    None
}

fn resolve_hint(node: &Node, label: Option<&str>, value: Option<&str>) -> Option<String> {
    let mut parts = [""; 3];
    let mut len = 0usize;
    if let Some(desc) = node.description().map(str::trim).filter(|s| !s.is_empty())
        && Some(desc) != label
    {
        parts[len] = desc;
        len += 1;
    }
    if value.is_none()
        && let Some(ph) = node.placeholder().map(str::trim).filter(|s| !s.is_empty())
        && Some(ph) != label
        && !parts[..len].contains(&ph)
    {
        parts[len] = ph;
        len += 1;
    }
    if let Some(rd) = node.role_description().map(str::trim).filter(|s| !s.is_empty())
        && Some(rd) != label
        && !parts[..len].contains(&rd)
    {
        parts[len] = rd;
        len += 1;
    }
    if len == 0 {
        return None;
    }
    let cap = parts[..len].iter().map(|s| s.len()).sum::<usize>() + (len - 1) * 2;
    let mut out = String::with_capacity(cap);
    for (i, part) in parts[..len].iter().enumerate() {
        if i > 0 {
            out.push_str(". ");
        }
        out.push_str(part);
    }
    Some(out)
}

fn format_number(value: f64) -> String {
    if (value - value.round()).abs() < 1e-6 {
        format!("{}", value.round() as i64)
    } else {
        let s = format!("{value:.2}");
        s.trim_end_matches('0').trim_end_matches('.').to_owned()
    }
}

#[inline]
fn clean_announcement(raw: &str) -> String {
    raw.replace('\u{200B}', "").trim().to_owned()
}

#[inline]
fn non_blank(s: &str) -> bool {
    !s.trim().is_empty()
}

#[inline]
fn is_internal_text_node(node: &Node) -> bool {
    node.role() == Role::TextRun
        || matches!(node.class_name(), Some(LINES_BOX_CLASS | LINE_CLASS))
}

#[inline]
const fn is_text_input(role: Role) -> bool {
    matches!(
        role,
        Role::TextInput
            | Role::MultilineTextInput
            | Role::SearchInput
            | Role::EmailInput
            | Role::NumberInput
            | Role::PasswordInput
            | Role::PhoneNumberInput
            | Role::UrlInput
            | Role::EditableComboBox
    )
}

#[inline]
fn is_atomic_control(role: Role) -> bool {
    roles::leaf_control(role)
        || is_text_input(role)
        || matches!(
            role,
            Role::Slider
                | Role::SpinButton
                | Role::ScrollBar
                | Role::ComboBox
                | Role::ColorWell
                | Role::Terminal
        )
}

#[inline]
const fn is_item_or_text_container(role: Role) -> bool {
    matches!(
        role,
        Role::ListItem
            | Role::TreeItem
            | Role::Row
            | Role::Cell
            | Role::GridCell
            | Role::ColumnHeader
            | Role::RowHeader
            | Role::Paragraph
            | Role::Article
    )
}

#[inline]
const fn is_status_or_meter(role: Role) -> bool {
    matches!(
        role,
        Role::Status
            | Role::Alert
            | Role::Tooltip
            | Role::ProgressIndicator
            | Role::Meter
            | Role::Timer
            | Role::Log
            | Role::Note
            | Role::Code
            | Role::Mark
            | Role::Blockquote
    )
}

#[inline]
fn is_scroll_container(node: &Node) -> bool {
    node.role() == Role::ScrollView
        || node.supports_action(Action::ScrollUp)
        || node.supports_action(Action::ScrollDown)
        || node.supports_action(Action::ScrollLeft)
        || node.supports_action(Action::ScrollRight)
}

#[inline]
fn scroll_axes_of(node: &Node) -> (bool, bool) {
    let can_y = node.supports_action(Action::ScrollUp) || node.supports_action(Action::ScrollDown);
    let can_x =
        node.supports_action(Action::ScrollLeft) || node.supports_action(Action::ScrollRight);
    (can_y, can_x)
}

#[inline]
fn supports_activate(node: &Node) -> bool {
    node.supports_action(Action::Click)
        || node.supports_action(Action::Expand)
        || node.supports_action(Action::Collapse)
        || (is_text_input(node.role()) && node.supports_action(Action::Focus))
}

#[inline]
fn is_node_actionable(node: &Node, is_focused: bool) -> bool {
    if node.role() == Role::ScrollView {
        return false;
    }
    node.supports_action(Action::Click)
        || node.supports_action(Action::Focus)
        || node.supports_action(Action::Increment)
        || node.supports_action(Action::Decrement)
        || node.supports_action(Action::CustomAction)
        || node.supports_action(Action::Expand)
        || node.supports_action(Action::Collapse)
        || is_text_input(node.role())
        || is_focused
}

#[inline]
fn mul_affine(a: Affine, b: Affine) -> Affine {
    let a = a.as_coeffs();
    let b = b.as_coeffs();
    Affine::new([
        a[0] * b[0] + a[2] * b[1],
        a[1] * b[0] + a[3] * b[1],
        a[0] * b[2] + a[2] * b[3],
        a[1] * b[2] + a[3] * b[3],
        a[0] * b[4] + a[2] * b[5] + a[4],
        a[1] * b[4] + a[3] * b[5] + a[5],
    ])
}

#[inline]
fn transform_rect(t: Affine, r: Rect) -> IosFrame {
    let c = t.as_coeffs();
    let xform = |x: f64, y: f64| (c[0] * x + c[2] * y + c[4], c[1] * x + c[3] * y + c[5]);
    let p0 = xform(r.x0, r.y0);
    let p1 = xform(r.x1, r.y0);
    let p2 = xform(r.x0, r.y1);
    let p3 = xform(r.x1, r.y1);
    let x0 = p0.0.min(p1.0).min(p2.0).min(p3.0);
    let y0 = p0.1.min(p1.1).min(p2.1).min(p3.1);
    let x1 = p0.0.max(p1.0).max(p2.0).max(p3.0);
    let y1 = p0.1.max(p1.1).max(p2.1).max(p3.1);
    IosFrame::new(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0))
}