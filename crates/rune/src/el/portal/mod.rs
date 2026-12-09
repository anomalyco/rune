//! Same-window inline portals: [`OverlayTarget`], [`EscapeBand`], [`El::overlay_target`],
//! [`El::portal`], and [`El::escape_band`].
//!
//! Callers declare a host-owned layer container with [`El::overlay_target`] and author overlays
//! inline beside their trigger with [`El::portal`]. During commit (`runtime/commit/portal.rs`),
//! each portal subtree is relocated once into its matching target container while retaining its
//! authoring-site logical owner context (`Provided<T>`, memo scope, RTL flow, inertness, stable
//! logical path prefix, modal membership, `focus_within`, and explicit single `aria-owns`
//! relation without duplicating accessibility tree children).

use std::borrow::Cow;
use std::fmt;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};

use rune_motion::Spring;

use crate::el::{El, Flow};

/// Process-wide fast-path flag flipped the first time any [`El::portal`] is constructed so apps
/// without inline portals skip portal tree scanning with a single relaxed atomic load.
static PORTAL_CREATED: AtomicBool = AtomicBool::new(false);

/// Whether [`El::portal`] has been called in this process.
#[inline]
pub(crate) fn any_portal_created() -> bool {
    PORTAL_CREATED.load(Ordering::Relaxed)
}

/// Named same-window host layer that receives overlays authored inline with [`El::portal`].
///
/// Declare the host container with [`El::overlay_target`] (typically a full-window pinned box
/// mounted after normal page content and modals), then attach overlays to triggers anywhere in
/// the same window:
///
/// ```
/// use rune::{OverlayTarget, col, el};
///
/// const POPOVERS: OverlayTarget = OverlayTarget::new("popovers");
///
/// let _view = el()
///     .child(el().key("trigger").portal(POPOVERS, col().key("menu")))
///     .child(el().key("popover-host").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).overlay_target(POPOVERS));
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct OverlayTarget {
    name: Cow<'static, str>,
}

impl OverlayTarget {
    /// Creates a compile-time named overlay target.
    #[inline]
    pub const fn new(name: &'static str) -> Self {
        Self { name: Cow::Borrowed(name) }
    }

    /// Creates an overlay target from a runtime string.
    #[inline]
    pub fn owned(name: impl Into<String>) -> Self {
        Self { name: Cow::Owned(name.into()) }
    }

    /// The target's name within the window.
    #[inline]
    pub fn name(&self) -> &str {
        &self.name
    }
}

impl From<&'static str> for OverlayTarget {
    #[inline]
    fn from(name: &'static str) -> Self {
        Self::new(name)
    }
}

impl From<String> for OverlayTarget {
    #[inline]
    fn from(name: String) -> Self {
        Self::owned(name)
    }
}

impl From<&OverlayTarget> for OverlayTarget {
    #[inline]
    fn from(target: &OverlayTarget) -> Self {
        target.clone()
    }
}

impl fmt::Display for OverlayTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.name)
    }
}

/// Dismissal precedence band for [`El::on_escape`] and [`El::modal`] surfaces (and as a default
/// band declared on an [`El::overlay_target`] host container).
///
/// Higher [`rank`](Self::rank) values dismiss before lower ones; ties break by topmost paint /
/// tree order. Unbanded surfaces sit at [`EscapeBand::DEFAULT`] (rank `0`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct EscapeBand {
    name: &'static str,
    rank: i32,
}

impl EscapeBand {
    /// Default dismissal band for unbanded surfaces (rank `0`).
    pub const DEFAULT: Self = Self::new("default", 0);
    /// Modal dialog band (rank `100`).
    pub const MODAL: Self = Self::new("modal", 100);
    /// Popover, menu, and combobox band above dialogs (rank `200`).
    pub const POPOVER: Self = Self::new("popover", 200);
    /// Tooltip and transient chrome band above popovers (rank `300`).
    pub const TOOLTIP: Self = Self::new("tooltip", 300);

    /// Declares a named escape dismissal band. Higher `rank` dismisses first.
    #[inline]
    pub const fn new(name: &'static str, rank: i32) -> Self {
        Self { name, rank }
    }

    /// Human-readable band name for diagnostics.
    #[inline]
    pub const fn name(self) -> &'static str {
        self.name
    }

    /// Numeric dismissal priority (higher dismisses first).
    #[inline]
    pub const fn rank(self) -> i32 {
        self.rank
    }
}

impl Default for EscapeBand {
    #[inline]
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl fmt::Display for EscapeBand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}({})", self.name, self.rank)
    }
}

/// One inline portal attachment queued on an [`El`] until commit relocates it.
#[derive(Clone)]
pub(crate) struct PortalEntry {
    pub(crate) target: OverlayTarget,
    pub(crate) content: El,
}

/// Split-tree ownership metadata stamped on a relocated portal root during commit.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PortalMeta {
    /// Target requested by [`El::portal`] (compared in `keep_epoch::same_cold` and read in tests).
    #[allow(dead_code)]
    pub(crate) target: OverlayTarget,
    /// Full tree path of the logical owner where [`El::portal`] was authored.
    pub(crate) owner_path: Rc<str>,
    /// Zero-based ordinal among [`El::portal`] attachments on that owner element.
    pub(crate) ordinal: u32,
    /// `true` when no live non-cyclic [`OverlayTarget`] matched and the portal fell back to the
    /// window's root layer instead of dropping content or focus.
    #[allow(dead_code)]
    pub(crate) fallback: bool,
    /// Inherited `El::inert` flag at the logical owner call site.
    pub(crate) owner_inert: bool,
    /// Inherited `El::selection_enabled(false)` state at the logical owner call site.
    pub(crate) owner_selection_off: bool,
    /// Inherited layout direction at the logical owner call site.
    pub(crate) owner_flow: Flow,
    /// Whether an explicit `El::dir` was active at the logical owner call site.
    pub(crate) owner_directed: bool,
    /// Inherited `El::instant_changes` flag at the logical owner call site.
    pub(crate) owner_instant_changes: bool,
    /// Inherited `El::instant_entrances` flag at the logical owner call site.
    pub(crate) owner_instant_entrances: bool,
    /// Inherited `El::trace_namespace` at the logical owner call site.
    pub(crate) owner_trace_namespace: Option<(&'static str, &'static str)>,
    /// Inherited explicit `El::motion` spring at the logical owner call site, if any.
    pub(crate) owner_motion: Option<Spring>,
    /// Default [`EscapeBand`] inherited from the resolved [`El::overlay_target`] host, if any.
    pub(crate) target_escape_band: Option<EscapeBand>,
}

/// Boxed portal state on [`crate::el::ElCold`] so non-portal elements pay zero allocations and
/// `size_of::<El>()` stays pinned at 192 bytes.
#[derive(Clone, Default)]
pub(crate) struct ElPortalCold {
    pub(crate) overlay_target: Option<OverlayTarget>,
    pub(crate) portals: Vec<PortalEntry>,
    pub(crate) meta: Option<PortalMeta>,
    pub(crate) escape_band: Option<EscapeBand>,
    /// Marked `true` on the logical owner after commit extracts one or more portals from it so
    /// incremental accessibility caching refreshes its `aria-owns` list when portals open, close,
    /// or become occluded.
    pub(crate) owns_portal: bool,
}

impl ElPortalCold {
    pub(crate) fn into_node(self) -> Option<Box<NodePortalCold>> {
        if self.overlay_target.is_none()
            && self.meta.is_none()
            && self.escape_band.is_none()
            && !self.owns_portal
        {
            return None;
        }
        Some(Box::new(NodePortalCold {
            overlay_target: self.overlay_target,
            meta: self.meta,
            escape_band: self.escape_band,
            owns_portal: self.owns_portal,
        }))
    }

    pub(crate) fn to_node(&self) -> Option<Box<NodePortalCold>> {
        if self.overlay_target.is_none()
            && self.meta.is_none()
            && self.escape_band.is_none()
            && !self.owns_portal
        {
            return None;
        }
        Some(Box::new(NodePortalCold {
            overlay_target: self.overlay_target.clone(),
            meta: self.meta.clone(),
            escape_band: self.escape_band,
            owns_portal: self.owns_portal,
        }))
    }
}

/// Boxed portal state on [`crate::runtime::types::NodeCold`] so `size_of::<Node>()` stays pinned
/// at 256 bytes.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct NodePortalCold {
    #[allow(dead_code)]
    pub(crate) overlay_target: Option<OverlayTarget>,
    pub(crate) meta: Option<PortalMeta>,
    pub(crate) escape_band: Option<EscapeBand>,
    pub(crate) owns_portal: bool,
}

impl crate::el::ElCold {
    #[inline]
    pub(crate) fn portal_mut(&mut self) -> &mut ElPortalCold {
        self.portal.get_or_insert_with(|| Box::new(ElPortalCold::default()))
    }
}

impl El {
    /// Declares this element as the host-owned overlay layer for `target` within the same window.
    ///
    /// Overlays attached anywhere in this window via [`El::portal`] targeting `target` are placed
    /// into this container's children during commit, escaping ancestor overflow clips and stacking
    /// in this host's z-order. If multiple elements in the same window claim the same target name,
    /// the last one in tree order wins and a deduplicated warning is recorded. Passing an empty
    /// name clears any previously set target on this element.
    pub fn overlay_target(mut self, target: impl Into<OverlayTarget>) -> Self {
        let target = target.into();
        if target.name().is_empty() {
            if let Some(c) = self.cold.get_mut_if_some()
                && let Some(p) = c.portal.as_deref_mut()
            {
                p.overlay_target = None;
            }
            return self;
        }
        self.cold_mut().portal_mut().overlay_target = Some(target);
        self
    }

    /// Mounts `content` into the same-window container declared with [`El::overlay_target`]`(target)`
    /// while keeping `self` as its logical owner.
    ///
    /// - **Paint and hit-testing** follow `target`, escaping ancestor overflow clips and stacking
    ///   above lower layers and modals (and lifting automatically if `target` precedes `self` in
    ///   tree order).
    /// - **Logical context and lifetime** follow this call site: `content` is evaluated under the
    ///   active [`Cx::provide`](crate::Cx::provide) and [`memo`](crate::memo) scope, inherits
    ///   authoring-site direction (`El::dir`), inertness, selection disablement, and instant-change
    ///   flags, keeps a stable path under `self` (so two triggers sharing a target never collide),
    ///   keeps `self`'s `focus_within` active while focused, joins `self`'s enclosing modal surface,
    ///   and unmounts cleanly when `self` unmounts.
    /// - **Accessibility** emits `content` **once** under `target` (never duplicated as a physical
    ///   child of `self`) and adds an explicit `aria-owns` relation on `self` pointing to `content`.
    /// - **Missing target fallback:** if no matching non-cyclic [`El::overlay_target`] is mounted
    ///   in the window, `content` falls back to the window's root layer (out of flow) and records
    ///   a deduplicated diagnostic via [`Runtime::portal_warnings`](crate::Runtime::portal_warnings)
    ///   without panicking or dropping focus.
    ///
    /// Calling `.portal(...)` multiple times on the same element mounts each overlay in
    /// declaration order (for example, a dismiss scrim followed by a popover surface).
    pub fn portal(mut self, target: impl Into<OverlayTarget>, content: El) -> Self {
        PORTAL_CREATED.store(true, Ordering::Relaxed);
        self.cold_mut().portal_mut().portals.push(PortalEntry {
            target: target.into(),
            content,
        });
        self
    }

    /// Assigns an explicit [`EscapeBand`] dismissal precedence to this element.
    ///
    /// On an [`El::on_escape`] or [`El::modal`] surface, higher [`EscapeBand::rank`] dismisses
    /// first, with ties broken by topmost paint/tree order. On an [`El::overlay_target`] host (or
    /// any container), sets the default band inherited by descendant and portaled surfaces unless
    /// they specify their own [`El::escape_band`].
    pub fn escape_band(mut self, band: EscapeBand) -> Self {
        self.cold_mut().portal_mut().escape_band = Some(band);
        self
    }
}