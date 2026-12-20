//! Core accessibility POD types, type-erased [`A11yTreeSlot`], covered-window pacing state
//! machine, and lazy `OnceLock` hook table (`A11Y_HOOK`) decoupling `rune-runtime` core from
//! `crate::a11y`.
//!
//! `SemanticRevision`, `SemanticActionFence`, `SemanticActionRejection`, `QueuedActionFence`,
//! `SelectTextAct`, `DelegateAct`, `A11yAct`, `Changes`, `A11yModalMask`, `A11yWalkStats`,
//! `Line`, `A11yAuditRule`, `A11yIssue`, `A11yAuditOptions`, and `covered` live here and are
//! re-exported by `crate::a11y` and `crate::runtime::semantic` with zero public API drift.
//! `AccessibilityLink` lives in `super::link` (alongside `super::host_bridge` and
//! `super::throttle`) and dispatches tree builds, action resolution, pacing classification, and
//! `RUNE_A11Y_LOG` checks into `rune-runtime-a11y` through `A11Y_HOOK`.
//!
//! Until `rune-runtime-a11y` is extracted into its own crate, the first call into [`a11y`]
//! invokes a registered `A11Y_HOOK_BOOTSTRAP` callback if present, and otherwise installs the
//! concrete `crate::a11y` table when `any(feature = "a11y-tree", test)` is active (or returns
//! the non-poisoning no-op [`DEFAULT_A11Y`] table in lean stub builds).

#![forbid(unsafe_code)]

use std::any::Any;
use std::borrow::Cow;
use std::fmt;
use std::sync::OnceLock;

use rune_motion::NodeId;

use super::{SemanticHost, SemanticView, TreeCommitTarget};
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub use crate::a11y::tree::Walk;
#[doc(hidden)] pub use crate::a11y::{
    Action, ActionData, ActionRequest, NodeId as A11yNodeId, Role, TreeId, TreeUpdate, UpdateKind,
};
use crate::el::Tx;
use crate::machine::Effects;
use crate::runtime::AppDriver;

/// Type-erased slot owning an activated accessibility tree (`crate::a11y::tree::A11yTree`) inside
/// [`HostState`](crate::runtime::HostState) so core runtime modules never name `A11yTree`.
#[doc(hidden)] pub trait A11yTreeSlot: Any {
    /// Releases oversized buffers and updates memory gauges during `RuntimeCore::rest`.
    fn rest(&mut self);
    /// Returns a shared `Any` reference for downcasting inside `runtime::semantic`.
    fn as_any(&self) -> &dyn Any;
    /// Returns a mutable `Any` reference for downcasting inside `runtime::semantic`.
    fn as_any_mut(&mut self) -> &mut dyn Any;
}

/// The window or overlay itself.
#[doc(hidden)] pub const ROOT: A11yNodeId = A11yNodeId(1);
/// The help tooltip Rune draws, when one shows.
#[doc(hidden)] pub const TOOLTIP: A11yNodeId = A11yNodeId(2);
/// `Tx::announce`'s live region.
#[doc(hidden)] pub const ANNOUNCER: A11yNodeId = A11yNodeId(3);

const SUB: u32 = 16;
const LINK_BASE: u64 = 0x8000;
const BLOCK_BASE: u64 = 0xD000;

/// Accessibility node identifier for retained element `id`.
#[inline(always)] #[doc(hidden)] pub fn element_id(id: NodeId) -> A11yNodeId { A11yNodeId(id.0 << SUB) }

/// Accessibility node identifier for inline link `k` owned by retained element `id`.
#[inline(always)] #[doc(hidden)] pub fn link_id(id: NodeId, k: usize) -> A11yNodeId { A11yNodeId((id.0 << SUB) | (LINK_BASE + k as u64).min(BLOCK_BASE - 1)) }

/// The runtime node an AccessKit id names, and which of its own nodes: `0` the element, a line
/// `1..LINK_BASE`, a link `LINK_BASE..BLOCK_BASE`, a block `BLOCK_BASE..ICON_BASE`, a named
/// inline icon from `ICON_BASE`.
#[inline(always)] #[doc(hidden)] pub fn split_id(id: A11yNodeId) -> (NodeId, u64) { (NodeId(id.0 >> SUB), id.0 & ((1 << SUB) - 1)) }

/// Monotonic per-runtime revision assigned to each emitted accessibility `TreeUpdate`.
///
/// `SemanticRevision::NONE` (`0`) indicates no tree update has been emitted yet (or a link has
/// been deactivated before publishing a fresh tree). Revisions assigned to updates start at `1`
/// and never reset backwards across deactivation/reactivation or surface re-adoption on the same
/// runtime, so stale actions from an earlier client generation never collide with a new one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[doc(hidden)] pub struct SemanticRevision(u64);

impl SemanticRevision {
    /// Sentinel representing the absence of any published revision.
    #[doc(hidden)] pub const NONE: Self = Self(0);

    /// Wraps a raw revision counter.
    #[inline] #[doc(hidden)] pub const fn new(raw: u64) -> Self { Self(raw) }

    /// True when no revision has been published (`self == Self::NONE`).
    #[inline] #[doc(hidden)] pub const fn is_none(self) -> bool { self.0 == 0 }
}

impl fmt::Display for SemanticRevision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "r{}", self.0) }
}

/// Runtime-side staleness fence applied when admitting and executing an accessibility action.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum SemanticActionFence {
    /// No revision token supplied (direct or legacy caller). Live mount, non-exiting, and modal
    /// allowance checks still run at both intake and execution time.
    #[default]
    Unfenced,
    /// Action must belong to the active tree generation (`rev >= reset_revision` and
    /// `rev <= current_revision`), target a node present in the active published tree, and target
    /// a live, allowed, non-exiting retained element. Incremental node mutations (label, value,
    /// caret, bounds, or scroll offset changes) within the same generation keep the action valid
    /// so repeat scrolls, dictation/braille edits, and clicks on moving or relabeled controls are
    /// never dropped.
    Generation(SemanticRevision),
}

impl SemanticActionFence {
    /// True when the action carries a [`SemanticRevision`] generation token.
    #[inline] #[doc(hidden)] pub const fn is_revisioned(self) -> bool { !matches!(self, Self::Unfenced) }
}

/// Reason the runtime rejected an accessibility action before mutating state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum SemanticActionRejection {
    /// No accessibility tree is active, or no initial revision has been emitted yet.
    InactiveTree,
    /// A full tree reset/activation is pending or `Cx::a11y_active` requires a commit first.
    ResetPending,
    /// Action revision is zero, predates the latest reset, or exceeds `current`.
    StaleRevision {
        requested: SemanticRevision,
        current: SemanticRevision,
    },
    /// Target node is `ROOT`, absent from the published/live tree, replaced, exiting, or occluded.
    NodeUnmounted { target: A11yNodeId },
    /// Target node is live and satisfies the fence, but is disabled, read-only, or rejects the action.
    Unsupported,
}

/// Execution-time fence stored on queued accessibility actions inside `ActionQueue`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct QueuedActionFence {
    #[doc(hidden)] pub target: A11yNodeId,
    #[doc(hidden)] pub node_id: NodeId,
    #[doc(hidden)] pub fence: SemanticActionFence,
}

impl QueuedActionFence {
    /// True when the queued action is tied to a client-published [`SemanticRevision`] generation.
    #[inline] #[doc(hidden)] pub const fn is_revisioned(self) -> bool { self.fence.is_revisioned() }
}

/// Boxed payload for [`A11yAct::SelectText`] so common accessibility actions stay `<= 32 B`.
#[doc(hidden)] pub struct SelectTextAct {
    #[doc(hidden)] pub anchor_path: Box<str>,
    #[doc(hidden)] pub anchor: usize,
    #[doc(hidden)] pub focus_path: Box<str>,
    #[doc(hidden)] pub focus: usize,
}

/// Boxed payload for [`A11yAct::Delegate`] so common accessibility actions stay `<= 32 B`.
#[doc(hidden)] pub struct DelegateAct {
    #[doc(hidden)] pub target_key: Box<str>,
    #[doc(hidden)] pub action: Action,
    #[doc(hidden)] pub proxy: Option<NodeId>,
}

/// Boxed payload for [`A11yAct::DelegateText`] so common accessibility actions stay `<= 32 B`.
#[doc(hidden)] pub struct DelegateTextAct {
    #[doc(hidden)] pub node_id: NodeId,
    #[doc(hidden)] pub text_hash: Option<u64>,
    #[doc(hidden)] pub payload: DelegateTextPayload,
}

/// Queued payload carried by [`DelegateTextAct`], zeroizing strings on drop until delivery.
#[doc(hidden)] pub enum DelegateTextPayload {
    SetTextSelection { anchor: usize, focus: usize },
    ReplaceSelectedText(rune_core::zeroize::Zeroizing<String>),
    SetValue(rune_core::zeroize::Zeroizing<String>),
}

/// An action request resolved against the tree it named, run at the next frame.
#[doc(hidden)] pub enum A11yAct {
    /// Focus the element, or one of its text's links.
    Focus(Option<usize>),
    Step(i32),
    SetNumericValue(f64),
    SetValue(rune_core::zeroize::Zeroizing<String>),
    Replace(rune_core::zeroize::Zeroizing<String>),
    /// Anchor and focus, in the field's display bytes.
    Select(usize, usize),
    /// Caret-browsing selection across one or two mounted selectable texts.
    SelectText(Box<SelectTextAct>),
    ScrollIntoView,
    /// Pages (or, with `false`, lines) down and right.
    Scroll { x: i32, y: i32, pages: bool },
    /// Set scroll offset on one or both axes (`set_x`/`set_y` select which axes update so a
    /// single-axis request leaves the sibling axis at its live runtime offset).
    ScrollTo { x: f64, y: f64, set_x: bool, set_y: bool },
    /// Delegate an unhandled element action to the nearest ancestor `El::on_a11y_action`.
    Delegate(Box<DelegateAct>),
    /// Delegate a text action to the element's own `El::on_a11y_text_action`.
    DelegateText(Box<DelegateTextAct>),
    /// Run a custom accessibility action registered via `El::a11y_action`.
    CustomAction(String),
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<A11yAct>() <= 32);

impl fmt::Debug for A11yAct {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Focus(link) => f.debug_tuple("Focus").field(link).finish(),
            Self::Step(delta) => f.debug_tuple("Step").field(delta).finish(),
            Self::SetNumericValue(value) => f.debug_tuple("SetNumericValue").field(value).finish(),
            Self::SetValue(_) => f.debug_tuple("SetValue").field(&"[redacted]").finish(),
            Self::Replace(_) => f.debug_tuple("Replace").field(&"[redacted]").finish(),
            Self::Select(a, b) => f.debug_tuple("Select").field(a).field(b).finish(),
            Self::SelectText(s) => f.debug_struct("SelectText").field("anchor_path", &s.anchor_path).field("anchor", &s.anchor).field("focus_path", &s.focus_path).field("focus", &s.focus).finish(),
            Self::ScrollIntoView => f.write_str("ScrollIntoView"),
            Self::Scroll { x, y, pages } => f.debug_struct("Scroll").field("x", x).field("y", y).field("pages", pages).finish(),
            Self::ScrollTo { x, y, set_x, set_y } => f.debug_struct("ScrollTo").field("x", &set_x.then_some(*x)).field("y", &set_y.then_some(*y)).finish(),
            Self::Delegate(d) => f.debug_struct("Delegate").field("target_key", &d.target_key).field("action", &d.action).finish(),
            Self::DelegateText(d) => match &d.payload {
                DelegateTextPayload::SetTextSelection { anchor, focus } => f.debug_struct("SetTextSelection").field("anchor", anchor).field("focus", focus).finish(),
                DelegateTextPayload::ReplaceSelectedText(_) => f.debug_tuple("ReplaceSelectedText").field(&"[redacted]").finish(),
                DelegateTextPayload::SetValue(_) => f.debug_tuple("SetValue").field(&"[redacted]").finish(),
            },
            Self::CustomAction(id) => f.debug_tuple("CustomAction").field(id).finish(),
        }
    }
}

/// What an update changed that AccessKit's platform adapters don't announce: nodes added,
/// removed or reordered, and boxes that moved (a scroll). Windows hosts raise WinEvents for
/// them, so tools waiting on a reaction to their input see one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct Changes {
    pub structure: bool,
    pub moved: bool,
}

/// Which nodes stay visible in the accessibility tree and web mirror while an `El::modal` is
/// open. Active modal members and (for anchored popup modals such as `menu` or `listbox`)
/// their anchor trigger subtrees are in `included`; `outer_modal` marks enclosing outer modals
/// that contain a kept trigger; `ancestor` marks all strict ancestors of `included` nodes.
#[doc(hidden)] pub struct A11yModalMask {
    #[doc(hidden)] pub included: Vec<bool>,
    #[doc(hidden)] pub outer_modal: Vec<bool>,
    #[doc(hidden)] pub ancestor: Vec<bool>,
}

impl A11yModalMask {
    #[inline] #[doc(hidden)] pub fn visible(&self, i: usize) -> bool { self.included[i] || self.ancestor[i] }
}

/// Deterministic walk counters for unit tests verifying clean-subtree skipping.
#[cfg(any(test, feature = "test-helpers"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct A11yWalkStats {
    /// Nodes whose `spoken_text` / `label` own-content hash was recomputed.
    #[doc(hidden)] pub content_hashed: usize,
    /// Nodes whose geometry hash (`node_geom_hash`) was evaluated during Step 1.
    #[doc(hidden)] pub geom_hashed: usize,
    /// Nodes evaluated via `a11y_visit_node` (not skipped inside a clean subtree).
    #[doc(hidden)] pub nodes_visited: usize,
    /// Nodes skipped inside reused clean subtrees.
    #[doc(hidden)] pub nodes_skipped: usize,
    /// Maximal clean subtrees reused without walking their descendants.
    #[doc(hidden)] pub subtrees_skipped: usize,
    /// Whether the update took the focus-only fast path skipping the full `a11y_walk`.
    #[doc(hidden)] pub focus_only: bool,
}

/// One laid-out run or visual line: its bytes in the drawn text and each character's place in points.
#[doc(hidden)] pub struct Line {
    pub range: std::ops::Range<usize>,
    /// Substituted spoken text when this run contains labelled replaced inline images or omits
    /// `El::uncopied` bytes (`None` means use `&content[self.range]` directly).
    pub text: Option<String>,
    /// Raw byte offsets in `content` for each character index (`lengths.len() + 1` entries),
    /// populated only when `text.is_some()` so caret/selection mapping stays on char boundaries.
    #[doc(hidden)] pub raw_offsets: Option<Vec<usize>>,
    pub rect: [f32; 4],
    pub lengths: Vec<u8>,
    pub positions: Vec<f32>,
    pub widths: Vec<f32>,
    pub word_starts: Vec<u8>,
    pub rtl: bool,
    pub continues_line: bool,
    pub spelling_error: bool,
    pub lang: Option<crate::text::Language>,
}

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
    /// Control whose explicit `.label()` does not contain its visible label words (WCAG 2.5.3).
    LabelInNameMismatch,
    /// Duplicate computed accessible names among focusable siblings in a list or toolbar.
    DuplicateSiblingName,
    /// Text contrast below threshold against the composited solid fill behind it (WCAG 1.4.3, opt-in).
    LowTextContrast,
    /// Control or disclosure whose `El::controls` (`aria-controls`) key does not resolve to a mounted node (opt-in).
    DanglingControls,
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
            Self::DanglingControls => 1 << 7,
        }
    }

    /// Stable kebab-case rule slug used in JSON-RPC responses and `rune inspect a11y-audit`.
    #[inline] pub const fn as_str(self) -> &'static str {
        match self {
            Self::UnnamedControl => "unnamed-control",
            Self::FocusRoleMismatch => "focus-role-mismatch",
            Self::SmallTarget => "small-target",
            Self::UnnamedImage => "unnamed-image",
            Self::LabelInNameMismatch => "label-in-name-mismatch",
            Self::DuplicateSiblingName => "duplicate-sibling-name",
            Self::LowTextContrast => "low-text-contrast",
            Self::DanglingControls => "dangling-controls",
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
            "dangling-controls" => Some(Self::DanglingControls),
            _ => None,
        }
    }
}

impl fmt::Display for A11yAuditRule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(self.as_str()) }
}

const DEFAULT_AUDIT_RULES: u8 = A11yAuditRule::UnnamedControl.bit()
    | A11yAuditRule::FocusRoleMismatch.bit()
    | A11yAuditRule::SmallTarget.bit()
    | A11yAuditRule::UnnamedImage.bit()
    | A11yAuditRule::LabelInNameMismatch.bit()
    | A11yAuditRule::DuplicateSiblingName.bit();

const ALL_AUDIT_RULES: u8 = DEFAULT_AUDIT_RULES | A11yAuditRule::LowTextContrast.bit() | A11yAuditRule::DanglingControls.bit();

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
    #[cfg(any(feature = "a11y-tree", test))] #[doc(hidden)] pub min_target_size: f32,
    #[cfg(any(feature = "a11y-tree", test))] #[doc(hidden)] pub min_text_contrast: f32,
    #[cfg(any(feature = "a11y-tree", test))] #[doc(hidden)] pub min_large_text_contrast: f32,
    #[cfg(any(feature = "a11y-tree", test))] allowed_keys: Vec<String>,
}

impl Default for A11yAuditOptions { #[inline] fn default() -> Self { Self::new() } }

impl A11yAuditOptions {
    /// Default options: structural rules 1–6 enabled, `LowTextContrast` disabled, `24.0` pt
    /// minimum target size, and WCAG AA `4.5:1` / `3.0:1` contrast thresholds.
    #[inline] pub fn new() -> Self {
        Self {
            rules: DEFAULT_AUDIT_RULES,
            #[cfg(any(feature = "a11y-tree", test))] min_target_size: 24.0,
            #[cfg(any(feature = "a11y-tree", test))] min_text_contrast: 4.5,
            #[cfg(any(feature = "a11y-tree", test))] min_large_text_contrast: 3.0,
            #[cfg(any(feature = "a11y-tree", test))] allowed_keys: Vec::new(),
        }
    }

    /// Enables every audit rule, including opt-in [`A11yAuditRule::LowTextContrast`].
    #[cfg(any(feature = "a11y-tree", test))]
    #[inline] pub fn all() -> Self { Self { rules: ALL_AUDIT_RULES, ..Self::new() } }
    /// Enables every audit rule, including opt-in [`A11yAuditRule::LowTextContrast`].
    #[cfg(not(any(feature = "a11y-tree", test)))]
    #[inline] pub fn all() -> Self { Self { rules: ALL_AUDIT_RULES } }

    /// Enables `rule`.
    #[inline] pub fn enable(mut self, rule: A11yAuditRule) -> Self { self.rules |= rule.bit(); self }
    /// Disables `rule`.
    #[inline] pub fn disable(mut self, rule: A11yAuditRule) -> Self { self.rules &= !rule.bit(); self }

    /// Returns whether `rule` is enabled.
    #[inline] pub const fn is_enabled(&self, rule: A11yAuditRule) -> bool { (self.rules & rule.bit()) != 0 }

    /// Suppresses issues reported on the element keyed `key`.
    #[cfg(any(feature = "a11y-tree", test))]
    #[inline] pub fn allow_key(mut self, key: impl Into<String>) -> Self { self.allowed_keys.push(key.into()); self }
    /// Suppresses issues reported on the element keyed `key` (no-op when `a11y-tree` is disabled).
    #[cfg(not(any(feature = "a11y-tree", test)))]
    #[inline] pub fn allow_key(self, _key: impl Into<String>) -> Self { self }
    /// Sets the minimum hit target width and height in logical points (default `24.0`).
    #[cfg(any(feature = "a11y-tree", test))]
    #[inline] pub fn min_target_size(mut self, pt: f32) -> Self { if pt.is_finite() && pt >= 0.0 { self.min_target_size = pt; } self }
    /// Sets the minimum hit target width and height in logical points (no-op when `a11y-tree` is disabled).
    #[cfg(not(any(feature = "a11y-tree", test)))]
    #[inline] pub fn min_target_size(self, _pt: f32) -> Self { self }
    /// Enables or disables [`A11yAuditRule::LowTextContrast`].
    #[inline] pub fn with_contrast(self, enabled: bool) -> Self {
        if enabled { self.enable(A11yAuditRule::LowTextContrast) } else { self.disable(A11yAuditRule::LowTextContrast) }
    }

    /// Enables or disables [`A11yAuditRule::DanglingControls`].
    #[cfg(any(feature = "a11y-tree", test))]
    #[inline] pub fn with_dangling_controls(self, enabled: bool) -> Self {
        if enabled { self.enable(A11yAuditRule::DanglingControls) } else { self.disable(A11yAuditRule::DanglingControls) }
    }

    #[cfg(any(feature = "a11y-tree", test))]
    #[inline] #[doc(hidden)] pub fn allows_key(&self, key: Option<&str>) -> bool { key.is_some_and(|k| self.allowed_keys.iter().any(|allowed| allowed == k)) }
}

/// Covered-window screen-reader refresh pacing state machine (`#6935`).
#[doc(hidden)] pub mod covered {
    use crate::machine::Effects;

    /// Coalescing interval (seconds on the runtime logical clock) for covered screen-reader
    /// refreshes. Matches `crate::a11y::throttle::MOTION_MAX_DEFER` (`1.0` s).
    #[doc(hidden)] pub const INTERVAL_SECS: f64 = 1.0;

    /// Pacing state for covered-window screen-reader tree refreshes.
    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    #[doc(hidden)] pub enum State {
        /// No covered refresh is scheduled.
        #[default]
        Idle,
        /// A dirty covered update armed a one-shot non-drawing build at logical clock `due`.
        Armed { due: f64 },
    }

    impl State {
        /// Wake deadline on the runtime logical clock (`f64` seconds), or `None` when idle.
        #[inline] #[doc(hidden)] pub fn deadline(&self) -> Option<f64> {
            #[cfg(any(feature = "a11y-tree", test))]
            match *self {
                Self::Idle => None,
                Self::Armed { due } => Some(due),
            }
            #[cfg(not(any(feature = "a11y-tree", test)))]
            None
        }

        /// Disarms any pending covered refresh deadline via [`Event::Reset`].
        #[inline] #[doc(hidden)] pub fn reset(&mut self) {
            let effects = step(self, Event::Reset);
            debug_assert!(effects.is_empty());
        }
    }

    /// Inputs to [`step`].
    #[derive(Clone, Copy, Debug, PartialEq)]
    #[doc(hidden)] pub enum Event {
        /// End of a covered wake at logical clock `now`. `eligible_dirty` is true when
        /// accessibility is active, an OS screen reader is active, and the runtime needs a commit.
        CoveredWake { now: f64, eligible_dirty: bool },
        /// Uncovered, deactivated accessibility, lost screen reader, or ran an immediate build.
        Reset,
    }

    /// Side effect emitted by [`step`].
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    #[doc(hidden)] pub enum Effect {
        /// Run one non-drawing covered build now so the accessibility tree catches up.
        BuildNow,
    }

    /// Pure transition for [`State`].
    #[doc(hidden)] pub fn step(state: &mut State, event: Event) -> Effects<Effect> {
        #[cfg(any(feature = "a11y-tree", test))]
        match event {
            Event::Reset | Event::CoveredWake { eligible_dirty: false, .. } => {
                *state = State::Idle;
                Effects::none()
            }
            Event::CoveredWake { now, eligible_dirty: true } => match *state {
                State::Idle => {
                    *state = State::Armed { due: now + INTERVAL_SECS };
                    Effects::none()
                }
                State::Armed { due } if now >= due => {
                    *state = State::Idle;
                    Effects::one(Effect::BuildNow)
                }
                State::Armed { .. } => Effects::none(),
            },
        }
        #[cfg(not(any(feature = "a11y-tree", test)))]
        {
            let _ = event;
            *state = State::Idle;
            Effects::none()
        }
    }
}

/// Whether strictly bounds/transform-only element updates are emitted or deferred for a turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum BoundsMode {
    /// Emit all changed bounds synchronously while keeping `scrolled_only` / `focus_only` fast paths.
    Emit,
    /// Suppress strictly bounds/transform-only updates while non-streaming motion is active.
    DeferInMotion,
    /// Force-flush bounds on the `MOTION_MAX_DEFER` deadline, bypassing geometry-skipping shortcuts.
    ForceFlush,
}

/// Host-turn flags passed from `AccessibilityLink` to desktop accessibility sync pacing.
#[cfg(any(feature = "a11y-tree", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct PacedTurn {
    #[doc(hidden)] pub live_visible: bool,
    #[doc(hidden)] pub dragging: bool,
    #[doc(hidden)] pub scroll_active: bool,
    #[doc(hidden)] pub window_motion_moving: bool,
}

/// Dispatch table routing core runtime accessibility calls to `rune-runtime-a11y`.
#[derive(Clone, Copy)]
#[allow(clippy::type_complexity)]
#[doc(hidden)] pub struct A11yHooks {
    #[doc(hidden)] pub activate: fn(&mut SemanticHost<'_>, &str),
    #[doc(hidden)] pub activation_build_pending: fn(SemanticView<'_>) -> bool,
    #[doc(hidden)] pub clear_activation_build: fn(&mut SemanticHost<'_>),
    #[doc(hidden)] pub deactivate: fn(&mut SemanticHost<'_>),
    #[doc(hidden)] pub view_changed: fn(SemanticView<'_>) -> bool,
    #[doc(hidden)] pub active: fn(SemanticView<'_>) -> bool,
    #[cfg(any(test, feature = "test-helpers"))] #[doc(hidden)] pub streaming_active: fn(SemanticView<'_>) -> bool,
    #[doc(hidden)] pub urgent: fn(SemanticView<'_>) -> bool,
    #[doc(hidden)] pub changes: fn(SemanticView<'_>) -> Changes,
    #[doc(hidden)] pub update_with_revision: fn(&mut SemanticHost<'_>, BoundsMode) -> Option<(TreeUpdate, SemanticRevision)>,
    #[doc(hidden)] pub sync_in_place: fn(&mut SemanticHost<'_>, BoundsMode, &mut dyn TreeCommitTarget, &mut dyn FnMut(SemanticRevision)) -> Option<SemanticRevision>,
    #[cfg(any(feature = "a11y-tree", test))] #[doc(hidden)] pub prepare_batch: fn(&mut SemanticHost<'_>, BoundsMode, &mut crate::a11y::batch::RecycledBatchBufs, &mut dyn FnMut(SemanticRevision)) -> Option<crate::a11y::batch::PreparedBatch>,
    #[cfg(any(feature = "a11y-tree", test))] #[doc(hidden)] pub paced_bounds_mode: fn(SemanticView<'_>, &mut super::throttle::State, crate::time::Instant, std::time::Duration, PacedTurn) -> Option<BoundsMode>,
    #[doc(hidden)] pub log_enabled: fn() -> bool,
    #[cfg(any(test, feature = "test-helpers"))] #[doc(hidden)] pub current_revision: fn(SemanticView<'_>) -> SemanticRevision,
    #[cfg(any(test, feature = "test-helpers"))] #[doc(hidden)] pub update: fn(&mut SemanticHost<'_>) -> Option<TreeUpdate>,
    #[doc(hidden)] pub accessibility_tree: fn(SemanticView<'_>) -> TreeUpdate,
    #[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))] #[doc(hidden)] pub accessibility_json: fn(SemanticView<'_>) -> rune_json::Value,
    #[doc(hidden)] pub audit: fn(SemanticView<'_>, &A11yAuditOptions) -> Vec<A11yIssue>,
    #[doc(hidden)] pub audit_redacted: fn(SemanticView<'_>, &A11yAuditOptions, bool) -> Vec<A11yIssue>,
    #[doc(hidden)] pub action: fn(&mut SemanticHost<'_>, &ActionRequest) -> bool,
    #[doc(hidden)] pub action_fenced: fn(&mut SemanticHost<'_>, &ActionRequest, SemanticActionFence) -> Result<(), SemanticActionRejection>,
    #[doc(hidden)] pub set_scroll_offset_fenced: fn(&mut SemanticHost<'_>, TreeId, A11yNodeId, Option<f64>, Option<f64>, SemanticActionFence) -> Result<(), SemanticActionRejection>,
    #[doc(hidden)] pub verify_queued_fence: fn(SemanticView<'_>, QueuedActionFence) -> bool,
    #[doc(hidden)] pub action_ancestor: fn(SemanticView<'_>, usize) -> Option<usize>,
    #[doc(hidden)] pub queue_delegate: fn(&mut SemanticHost<'_>, usize, Action) -> bool,
    #[doc(hidden)] pub accessibility_action: fn(&mut SemanticHost<'_>, &str, Action, Option<ActionData>) -> bool,
    #[doc(hidden)] pub run_action: fn(&mut SemanticHost<'_>, &mut dyn AppDriver, String, A11yAct, &mut Tx) -> bool,
    #[doc(hidden)] pub role: fn(SemanticView<'_>, usize) -> Option<Role>,
    #[cfg(any(target_arch = "wasm32", feature = "headless", feature = "static-html-snapshot", any(test, feature = "test-helpers")))] #[doc(hidden)] pub role_description: for<'a> fn(SemanticView<'a>, usize) -> Option<&'a str>,
    #[doc(hidden)] pub active_descendant: fn(SemanticView<'_>, usize) -> Option<usize>,
    #[doc(hidden)] pub related_target: fn(SemanticView<'_>, usize, &str) -> Option<usize>,
    #[doc(hidden)] pub portal_owned: fn(SemanticView<'_>, usize) -> Vec<usize>,
    #[doc(hidden)] pub modal_mask: fn(SemanticView<'_>) -> Option<A11yModalMask>,
    #[doc(hidden)] pub in_tree_visible: fn(SemanticView<'_>, usize) -> bool,
    #[cfg(debug_assertions)] #[doc(hidden)] pub warn_nameless: fn(SemanticView<'_>),
    #[doc(hidden)] pub keyed: fn(SemanticView<'_>, usize, &str) -> Option<usize>,
    #[doc(hidden)] pub words: fn(SemanticView<'_>, usize) -> String,
    #[cfg(any(target_arch = "wasm32", feature = "headless", feature = "static-html-snapshot", any(test, feature = "test-helpers")))] #[doc(hidden)] pub help_name: for<'a> fn(SemanticView<'a>, usize) -> Option<Cow<'a, str>>,
    #[doc(hidden)] pub help_description: for<'a, 'b> fn(SemanticView<'a>, usize, Option<&'b str>) -> Option<Cow<'a, str>>,
    #[doc(hidden)] pub virtual_set_pos: fn(SemanticView<'_>, usize, Role) -> Option<(usize, Option<usize>, bool)>,
    #[doc(hidden)] pub caret_active_descendant: fn(SemanticView<'_>, usize) -> Option<usize>,
    #[doc(hidden)] pub with_accessible_name_lookup: fn(SemanticView<'_>, &mut dyn FnMut(&dyn Fn(usize) -> Option<String>)),
    #[doc(hidden)] pub inline_link_accessible_name: fn(&crate::el::TextSpec, Option<&crate::el::InputSpec>, &crate::text::Link) -> Option<String>,
    #[doc(hidden)] pub text_lines: fn(crate::text::TextFlow<'_>, &str, &[crate::text::PillChip], f32, [f32; 2]) -> Vec<Line>,
    #[doc(hidden)] pub text_piece_lines: fn(&crate::text::ParagraphLayout, crate::text::Piece<'_>, &str, f32, [f32; 2], Option<std::ops::Range<usize>>, bool) -> (Vec<Line>, bool),
    #[doc(hidden)] pub has_text_piece_lines: bool,
    #[doc(hidden)] pub text_geometry_lines: fn(&[crate::el::TextGeometryLine], &str, [f32; 2], f32) -> Vec<Line>,
    #[doc(hidden)] pub resolve_target_node_id: fn(A11yNodeId) -> Option<NodeId>,
    #[doc(hidden)] pub covered_step: fn(&mut covered::State, covered::Event) -> Effects<covered::Effect>,
    #[cfg(any(test, feature = "test-helpers"))] #[doc(hidden)] pub stamp_nodes_len: fn(SemanticView<'_>) -> usize,
    #[cfg(any(test, feature = "test-helpers"))] #[doc(hidden)] pub walk_builds_key_index: fn(SemanticView<'_>) -> bool,
    #[cfg(any(test, feature = "test-helpers"))] #[doc(hidden)] pub last_walk_stats: fn(SemanticView<'_>) -> A11yWalkStats,
    #[cfg(any(test, feature = "test-helpers"))] #[doc(hidden)] pub node_lines: for<'a> fn(SemanticView<'a>, usize) -> Option<(Cow<'a, str>, Vec<Line>)>,
    #[cfg(any(test, feature = "test-helpers"))] #[doc(hidden)] pub uses_long_field: fn(SemanticView<'_>, usize) -> bool,
    #[cfg(any(test, feature = "test-helpers"))] #[doc(hidden)] pub lines_box_print: fn(SemanticView<'_>, usize, &Walk) -> u64,
}

fn noop_accessibility_tree(_: SemanticView<'_>) -> TreeUpdate {
    TreeUpdate { nodes: Vec::new(), tree: None, tree_id: TreeId::ROOT, focus: ROOT, kind: UpdateKind::Full }
}
#[cfg(any(target_arch = "wasm32", feature = "headless", feature = "static-html-snapshot", any(test, feature = "test-helpers")))]
fn noop_role_description<'a>(_: SemanticView<'a>, _: usize) -> Option<&'a str> { None }
#[cfg(any(target_arch = "wasm32", feature = "headless", feature = "static-html-snapshot", any(test, feature = "test-helpers")))]
fn noop_help_name<'a>(_: SemanticView<'a>, _: usize) -> Option<Cow<'a, str>> { None }
fn noop_help_description<'a>(_: SemanticView<'a>, _: usize, _: Option<&str>) -> Option<Cow<'a, str>> { None }
#[cfg(any(test, feature = "test-helpers"))]
fn noop_node_lines<'a>(_: SemanticView<'a>, _: usize) -> Option<(Cow<'a, str>, Vec<Line>)> { None }
fn noop_with_accessible_name_lookup(_: SemanticView<'_>, f: &mut dyn FnMut(&dyn Fn(usize) -> Option<String>)) {
    let lookup = |_: usize| None;
    f(&lookup);
}
fn noop_sync_in_place(
    _: &mut SemanticHost<'_>,
    _: BoundsMode,
    _: &mut dyn TreeCommitTarget,
    _: &mut dyn FnMut(SemanticRevision),
) -> Option<SemanticRevision> {
    None
}
fn noop_covered_step(state: &mut covered::State, _: covered::Event) -> Effects<covered::Effect> {
    *state = covered::State::Idle;
    Effects::none()
}

#[doc(hidden)]
pub const DEFAULT_A11Y: A11yHooks = A11yHooks {
    activate: |_, _| {},
    activation_build_pending: |_| false,
    clear_activation_build: |_| {},
    deactivate: |_| {},
    view_changed: |_| false,
    active: |_| false,
    #[cfg(any(test, feature = "test-helpers"))] streaming_active: |_| false,
    urgent: |_| false,
    changes: |_| Changes::default(),
    update_with_revision: |_, _| None,
    sync_in_place: noop_sync_in_place,
    #[cfg(any(feature = "a11y-tree", test))] prepare_batch: |_, _, _, _| None,
    #[cfg(any(feature = "a11y-tree", test))] paced_bounds_mode: |_, _, _, _, _| None,
    log_enabled: || false,
    #[cfg(any(test, feature = "test-helpers"))] current_revision: |_| SemanticRevision::NONE,
    #[cfg(any(test, feature = "test-helpers"))] update: |_| None,
    accessibility_tree: noop_accessibility_tree,
    #[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))] accessibility_json: |_| rune_json::Value::Null,
    audit: |_, _| Vec::new(),
    audit_redacted: |_, _, _| Vec::new(),
    action: |_, _| false,
    action_fenced: |_, _, _| Err(SemanticActionRejection::InactiveTree),
    set_scroll_offset_fenced: |_, _, _, _, _, _| Err(SemanticActionRejection::InactiveTree),
    verify_queued_fence: |_, _| false,
    action_ancestor: |_, _| None,
    queue_delegate: |_, _, _| false,
    accessibility_action: |_, _, _, _| false,
    run_action: |_, _, _, _, _| false,
    role: |_, _| None,
    #[cfg(any(target_arch = "wasm32", feature = "headless", feature = "static-html-snapshot", any(test, feature = "test-helpers")))] role_description: noop_role_description,
    active_descendant: |_, _| None,
    related_target: |_, _, _| None,
    portal_owned: |_, _| Vec::new(),
    modal_mask: |_| None,
    in_tree_visible: |_, _| false,
    #[cfg(debug_assertions)] warn_nameless: |_| {},
    keyed: |_, _, _| None,
    words: |_, _| String::new(),
    #[cfg(any(target_arch = "wasm32", feature = "headless", feature = "static-html-snapshot", any(test, feature = "test-helpers")))] help_name: noop_help_name,
    help_description: noop_help_description,
    virtual_set_pos: |_, _, _| None,
    caret_active_descendant: |_, _| None,
    with_accessible_name_lookup: noop_with_accessible_name_lookup,
    inline_link_accessible_name: |_, _, _| None,
    text_lines: |_, _, _, _, _| Vec::new(),
    text_piece_lines: |_, _, _, _, _, _, _| (Vec::new(), false),
    has_text_piece_lines: false,
    text_geometry_lines: |_, _, _, _| Vec::new(),
    resolve_target_node_id: |_| None,
    covered_step: noop_covered_step,
    #[cfg(any(test, feature = "test-helpers"))] stamp_nodes_len: |_| 0,
    #[cfg(any(test, feature = "test-helpers"))] walk_builds_key_index: |_| false,
    #[cfg(any(test, feature = "test-helpers"))] last_walk_stats: |_| A11yWalkStats::default(),
    #[cfg(any(test, feature = "test-helpers"))] node_lines: noop_node_lines,
    #[cfg(any(test, feature = "test-helpers"))] uses_long_field: |_, _| false,
    #[cfg(any(test, feature = "test-helpers"))] lines_box_print: |_, _, _| 0,
};

static DEFAULT_A11Y_REF: A11yHooks = DEFAULT_A11Y;
static A11Y_HOOK: OnceLock<A11yHooks> = OnceLock::new();
static A11Y_HOOK_BOOTSTRAP: OnceLock<fn()> = OnceLock::new();

/// Registers the lazy accessibility-hook bootstrap callback; the first registration wins.
#[doc(hidden)] pub fn register_a11y_bootstrap(boot: fn()) {
    A11Y_HOOK_BOOTSTRAP.set(boot).ok();
}

/// Registers the accessibility runtime hook table; the first registration wins.
#[doc(hidden)] pub fn register_a11y(hooks: A11yHooks) -> &'static A11yHooks {
    A11Y_HOOK.get_or_init(|| hooks)
}

#[cold]
#[inline(never)]
fn init_a11y_hooks_cold() -> &'static A11yHooks {
    if A11Y_HOOK_BOOTSTRAP.get().is_none() {
        crate::runtime::host_hooks::ensure_el_hooks();
    }
    if let Some(hooks) = A11Y_HOOK.get() {
        return hooks;
    }
    if let Some(boot) = A11Y_HOOK_BOOTSTRAP.get() {
        boot();
    }
    A11Y_HOOK.get().unwrap_or(&DEFAULT_A11Y_REF)
}

/// Returns the active accessibility hook table, bootstrapping it lazily on first access.
#[inline(always)] #[doc(hidden)] pub fn a11y() -> &'static A11yHooks {
    if let Some(hooks) = A11Y_HOOK.get() {
        return hooks;
    }
    init_a11y_hooks_cold()
}

/// Runs `f` with a lazily populated per-traversal accessible-name lookup so full-tree walks
/// (`elements`, `collect_role_matches`) share one relation index without `O(N^2)` rebuilds.
#[inline] #[doc(hidden)] pub fn with_accessible_name_lookup<R>(
    view: SemanticView<'_>,
    f: impl FnOnce(&dyn Fn(usize) -> Option<String>) -> R,
) -> R {
    let mut f = Some(f);
    let mut out = None;
    (a11y().with_accessible_name_lookup)(view, &mut |lookup| {
        if let Some(f) = f.take() {
            out = Some(f(lookup));
        }
    });
    out.expect("with_accessible_name_lookup hook must invoke callback once")
}

#[inline] #[doc(hidden)] pub fn modal_mask(view: SemanticView<'_>) -> Option<A11yModalMask> { (a11y().modal_mask)(view) }
#[inline] #[doc(hidden)] pub fn in_tree_visible(view: SemanticView<'_>, j: usize) -> bool { (a11y().in_tree_visible)(view, j) }
#[inline] #[doc(hidden)] pub fn role(view: SemanticView<'_>, i: usize) -> Option<Role> { (a11y().role)(view, i) }
#[inline] #[doc(hidden)] pub fn action(host: &mut SemanticHost<'_>, request: &ActionRequest) -> bool { (a11y().action)(host, request) }
#[inline] #[doc(hidden)] pub fn inline_link_accessible_name(spec: &crate::el::TextSpec, input: Option<&crate::el::InputSpec>, link: &crate::text::Link) -> Option<String> { (a11y().inline_link_accessible_name)(spec, input, link) }
#[inline] #[doc(hidden)] pub fn text_lines(layout: crate::text::TextFlow<'_>, content: &str, pills: &[crate::text::PillChip], s: f32, origin: [f32; 2]) -> Vec<Line> { (a11y().text_lines)(layout, content, pills, s, origin) }
#[inline] #[doc(hidden)] pub fn text_piece_lines(pl: &crate::text::ParagraphLayout, p: crate::text::Piece<'_>, content: &str, s: f32, origin: [f32; 2], row_range: Option<std::ops::Range<usize>>, has_prior_output: bool) -> (Vec<Line>, bool) { (a11y().text_piece_lines)(pl, p, content, s, origin, row_range, has_prior_output) }
#[inline] #[doc(hidden)] pub fn supports_text_piece_lines() -> bool { a11y().has_text_piece_lines }
#[inline] #[doc(hidden)] pub fn text_geometry_lines(g: &[crate::el::TextGeometryLine], content: &str, origin: [f32; 2], z: f32) -> Vec<Line> { (a11y().text_geometry_lines)(g, content, origin, z) }
#[inline] #[doc(hidden)] pub fn resolve_target_node_id(ak_id: A11yNodeId) -> Option<NodeId> { (a11y().resolve_target_node_id)(ak_id) }
#[inline] #[doc(hidden)] pub fn covered_step(state: &mut covered::State, event: covered::Event) -> Effects<covered::Effect> { (a11y().covered_step)(state, event) }
