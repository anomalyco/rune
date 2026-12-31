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
use std::cell::Cell;
use std::fmt;
use std::rc::Rc;

use rune_motion::Spring;

use crate::el::{El, Flow};

rune_core::tls::thread_local! {
    /// Per-thread monotonic counter incremented whenever an [`El::portal`] is attached (or a memo
    /// placeholder carrying one is returned), sampled around each view build so commits without
    /// portals skip relocation in `O(1)` even after a transient portal opened and closed earlier.
    static PORTAL_GEN: Cell<u64> = const { Cell::new(0) };
    /// Per-thread monotonic counter incremented whenever a non-empty [`El::overlay_target`] is
    /// declared (or a memo placeholder carrying one is returned).
    static OVERLAY_TARGET_GEN: Cell<u64> = const { Cell::new(0) };
}

/// Records that an [`El::portal`] entered the element tree being built on this thread.
#[inline]
#[doc(hidden)] pub fn note_portal_seen() {
    PORTAL_GEN.with(|c| c.set(c.get().wrapping_add(1)));
}

/// Records that a non-empty [`El::overlay_target`] entered the element tree being built on this
/// thread.
#[inline]
#[doc(hidden)] pub fn note_overlay_target_seen() {
    OVERLAY_TARGET_GEN.with(|c| c.set(c.get().wrapping_add(1)));
}

/// Snapshot of this thread's portal-construction counter.
#[inline]
#[doc(hidden)] pub fn portal_gen() -> u64 {
    PORTAL_GEN.with(Cell::get)
}

/// Snapshot of this thread's overlay-target-construction counter.
#[inline]
#[doc(hidden)] pub fn overlay_target_gen() -> u64 {
    OVERLAY_TARGET_GEN.with(Cell::get)
}

/// Single-pass scan returning `(has_portal, has_overlay_target)` for `el` and its descendants,
/// skipping cached memo subtrees in `O(1)` and stopping as soon as both flags are `true`.
#[doc(hidden)] pub fn scan_portal_flags(el: &El) -> (bool, bool) {
    let mut found = (false, false);
    scan_portal_flags_into(el, &mut found);
    found
}

fn scan_portal_flags_into(root: &El, found: &mut (bool, bool)) {
    let mut stack = vec![root];
    while let Some(el) = stack.pop() {
        if let Some(p) = el.cold.get().and_then(|c| c.portal.as_deref()) {
            if !p.portals.is_empty() {
                found.0 = true;
            }
            if p.overlay_target.is_some() {
                found.1 = true;
            }
        }
        if let Some(m) = el.memo_children() {
            found.0 |= m.has_portal;
            found.1 |= m.has_overlay_target;
        }
        if found.0 && found.1 {
            return;
        }
        stack.extend(el.children.iter().rev());
    }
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
        Self {
            name: Cow::Borrowed(name),
        }
    }

    /// Creates an overlay target from a runtime string.
    #[inline]
    pub fn owned(name: impl Into<String>) -> Self {
        Self {
            name: Cow::Owned(name.into()),
        }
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
/// Governs Escape dismissal order only (modal isolation and hit-testing stack strictly by logical
/// nesting and paint order). Higher [`rank`](Self::rank) values dismiss before lower ones; ties
/// break by topmost paint/tree order. Unbanded surfaces sit at [`EscapeBand::DEFAULT`] (rank `0`).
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

/// Injective logical-path addressing slot for a relocated portal under its owner element.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum PortalSlot {
    /// Keyed portal content: `{owner}/#p/{escaped_key}` when `dup == 0`, or
    /// `{owner}/#p{dup}/{escaped_key}` when `dup >= 1` disambiguates duplicate keys on one owner.
    Keyed { dup: u32 },
    /// Unkeyed portal content: `{owner}/#p{ordinal}/#0` (zero-based among unkeyed portals on that
    /// owner, so toggling a keyed sibling never shifts unkeyed indices and vice versa).
    Unkeyed { ordinal: u32 },
}

/// One inline portal attachment queued on an [`El`] until commit relocates it.
#[derive(Clone)]
#[doc(hidden)] pub struct PortalEntry {
    pub target: OverlayTarget,
    #[doc(hidden)] pub content: El,
}

/// Bit-packed ownership and inheritance flags stored on [`PortalMeta`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct PortalFlags(u16);

impl PortalFlags {
    #[doc(hidden)] pub const FALLBACK: u16 = 1 << 0;
    pub const OWNER_HIDDEN: u16 = 1 << 1;
    #[doc(hidden)] pub const OWNER_INERT: u16 = 1 << 2;
    pub const OWNER_SELECTION_OFF: u16 = 1 << 3;
    #[doc(hidden)] pub const OWNER_FREEZE_WHILE_SELECTED: u16 = 1 << 4;
    pub const OWNER_IN_SECURE: u16 = 1 << 5;
    #[doc(hidden)] pub const OWNER_DIRECTED: u16 = 1 << 6;
    pub const OWNER_INSTANT_CHANGES: u16 = 1 << 7;
    #[doc(hidden)] pub const OWNER_INSTANT_ENTRANCES: u16 = 1 << 8;
    pub const OWNER_LANG_SET: u16 = 1 << 9;
    #[doc(hidden)] pub const OWNER_FONT_SYNTH_SET: u16 = 1 << 10;
    #[doc(hidden)] pub const OWNER_NO_SYNTH_WEIGHT: u16 = 1 << 11;
    #[doc(hidden)] pub const OWNER_NO_SYNTH_STYLE: u16 = 1 << 12;
    #[doc(hidden)] pub const OWNER_CALIBRATE_BASELINE_SET: u16 = 1 << 13;
    #[doc(hidden)] pub const OWNER_CALIBRATE_BASELINE: u16 = 1 << 14;

    #[inline]
    #[doc(hidden)] pub const fn from_bits(bits: u16) -> Self {
        Self(bits)
    }

    #[inline]
    #[doc(hidden)] pub const fn has(self, bit: u16) -> bool {
        (self.0 & bit) != 0
    }
}

/// Split-tree ownership metadata stamped on a relocated portal root during commit.
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub struct PortalMeta {
    /// Target requested by [`El::portal`] (compared in `keep_epoch::same_cold` and read in tests).
    #[allow(dead_code)]
    #[doc(hidden)] pub target: OverlayTarget,
    /// Full tree path of the logical owner where [`El::portal`] was authored.
    #[doc(hidden)] pub owner_path: Rc<str>,
    /// Key-addressed or unkeyed-ordinal slot under `owner_path`.
    #[doc(hidden)] pub slot: PortalSlot,
    /// Packed fallback and logical-owner inherited boolean flags.
    #[doc(hidden)] pub flags: PortalFlags,
    /// Inherited layout direction at the logical owner call site.
    #[doc(hidden)] pub owner_flow: Flow,
    /// Inherited `El::lang` at the logical owner call site when `owner_lang_set()` is true.
    #[doc(hidden)] pub owner_lang: Option<crate::text::Language>,
    /// Inherited `El::trace_namespace` at the logical owner call site (boxed to keep `PortalMeta <= 128 B`).
    #[doc(hidden)] pub owner_trace_namespace: Option<Box<(&'static str, &'static str)>>,
    /// Inherited explicit `El::motion` spring at the logical owner call site, if any.
    #[doc(hidden)] pub owner_motion: Option<Spring>,
    /// Default [`EscapeBand`] inherited from the resolved [`El::overlay_target`] host, if any.
    #[doc(hidden)] pub target_escape_band: Option<EscapeBand>,
}

impl PortalMeta {
    /// `true` when no live non-cyclic [`OverlayTarget`] matched and the portal fell back to the
    /// window's root layer instead of dropping content or focus.
    #[allow(dead_code)]
    #[inline]
    #[doc(hidden)] pub const fn fallback(&self) -> bool {
        self.flags.has(PortalFlags::FALLBACK)
    }

    #[inline]
    #[doc(hidden)] pub const fn owner_hidden(&self) -> bool {
        self.flags.has(PortalFlags::OWNER_HIDDEN)
    }

    #[inline]
    #[doc(hidden)] pub const fn owner_inert(&self) -> bool {
        self.flags.has(PortalFlags::OWNER_INERT)
    }

    #[inline]
    #[doc(hidden)] pub const fn owner_selection_off(&self) -> bool {
        self.flags.has(PortalFlags::OWNER_SELECTION_OFF)
    }

    #[inline]
    #[doc(hidden)] pub const fn owner_freeze_while_selected(&self) -> bool {
        self.flags.has(PortalFlags::OWNER_FREEZE_WHILE_SELECTED)
    }

    #[inline]
    #[doc(hidden)] pub const fn owner_in_secure(&self) -> bool {
        self.flags.has(PortalFlags::OWNER_IN_SECURE)
    }

    #[inline]
    #[doc(hidden)] pub const fn owner_directed(&self) -> bool {
        self.flags.has(PortalFlags::OWNER_DIRECTED)
    }

    #[inline]
    #[doc(hidden)] pub const fn owner_instant_changes(&self) -> bool {
        self.flags.has(PortalFlags::OWNER_INSTANT_CHANGES)
    }

    #[inline]
    #[doc(hidden)] pub const fn owner_instant_entrances(&self) -> bool {
        self.flags.has(PortalFlags::OWNER_INSTANT_ENTRANCES)
    }

    #[inline]
    #[doc(hidden)] pub const fn owner_lang_set(&self) -> bool {
        self.flags.has(PortalFlags::OWNER_LANG_SET)
    }

    #[inline]
    #[doc(hidden)] pub const fn owner_font_synthesis(&self) -> Option<crate::text::FontSynthesis> {
        if self.flags.has(PortalFlags::OWNER_FONT_SYNTH_SET) {
            Some(crate::text::FontSynthesis::new(
                !self.flags.has(PortalFlags::OWNER_NO_SYNTH_WEIGHT),
                !self.flags.has(PortalFlags::OWNER_NO_SYNTH_STYLE),
            ))
        } else {
            None
        }
    }

    #[inline]
    #[doc(hidden)] pub const fn owner_calibrate_baseline(&self) -> Option<bool> {
        if self.flags.has(PortalFlags::OWNER_CALIBRATE_BASELINE_SET) {
            Some(self.flags.has(PortalFlags::OWNER_CALIBRATE_BASELINE))
        } else {
            None
        }
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<PortalMeta>() <= 128);

/// Boxed portal state on [`crate::el::ElCold`] so non-portal elements pay zero allocations and
/// `size_of::<El>()` stays pinned at 192 bytes.
#[derive(Clone, Default)]
#[doc(hidden)] pub struct ElPortalCold {
    pub overlay_target: Option<OverlayTarget>,
    #[doc(hidden)] pub portals: Vec<PortalEntry>,
    pub meta: Option<PortalMeta>,
    #[doc(hidden)] pub escape_band: Option<EscapeBand>,
    /// Marked `true` on the logical owner after commit extracts one or more portals from it so
    /// incremental accessibility caching refreshes its relations when portals open, close, or
    /// become occluded.
    #[doc(hidden)] pub owns_portal: bool,
    /// Cached `SealFlags::PORTAL_PROPAGATE` bits for `portals` once sealed, gated by
    /// [`Self::SEALED_VALID`] and cleared to `0` on mutable access. Fits in the existing tail
    /// padding after `owns_portal` (0 B growth).
    pub(crate) sealed_flags: u16,
}

impl ElPortalCold {
    /// High bit set on [`Self::sealed_flags`] when the lower bits cache the sealed
    /// `SealFlags::PORTAL_PROPAGATE` union of [`Self::portals`].
    pub(crate) const SEALED_VALID: u16 = 1 << 15;

    /// Returns the cached `SealFlags::PORTAL_PROPAGATE` bits for `self.portals` when sealed.
    ///
    /// An empty `portals` slice always yields `Some(0)` so callers that drain `portals` directly
    /// (such as commit relocation) cannot observe stale bits.
    #[inline(always)]
    pub(crate) fn cached_portal_flags(&self) -> Option<u16> {
        if self.portals.is_empty() {
            return Some(0);
        }
        (self.sealed_flags & Self::SEALED_VALID != 0)
            .then_some(self.sealed_flags & !Self::SEALED_VALID)
    }

    #[doc(hidden)] pub fn into_node(self) -> Option<Box<NodePortalCold>> {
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

    #[doc(hidden)] pub fn to_node(&self) -> Option<Box<NodePortalCold>> {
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
#[doc(hidden)] pub struct NodePortalCold {
    pub overlay_target: Option<OverlayTarget>,
    #[doc(hidden)] pub meta: Option<PortalMeta>,
    pub escape_band: Option<EscapeBand>,
    #[doc(hidden)] pub owns_portal: bool,
}

const _: () = assert!(
    std::mem::size_of::<ElPortalCold>()
        == std::mem::size_of::<NodePortalCold>() + std::mem::size_of::<Vec<PortalEntry>>()
);

impl crate::el::ElCold {
    #[inline]
    #[doc(hidden)] pub fn portal_mut(&mut self) -> &mut ElPortalCold {
        let portal = self
            .portal
            .get_or_insert_with(|| Box::new(ElPortalCold::default()));
        portal.sealed_flags = 0;
        portal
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
            if let Some(r) = self.cold.rare_get_mut_if_some()
                && let Some(p) = r.portal.as_deref_mut()
            {
                p.overlay_target = None;
                p.sealed_flags = 0;
            }
            return self;
        }
        note_overlay_target_seen();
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
    ///   flags, keeps a stable key-addressed path under `self` (so hiding an earlier sibling portal
    ///   never remounts a keyed portal, and two triggers sharing a target never collide), keeps
    ///   `self`'s `focus_within` active while focused, joins `self`'s enclosing modal surface, and
    ///   unmounts cleanly when `self` unmounts.
    /// - **Accessibility** emits `content` **once** under `target` (never duplicated as a physical
    ///   child of `self`) and links `self` to `content` via `aria-owns` in AccessKit (and
    ///   non-reparenting `aria-controls` in the web DOM mirror).
    /// - **Missing target fallback:** if no matching non-cyclic [`El::overlay_target`] is mounted
    ///   in the window, `content` falls back to the window's root layer (out of flow) and records
    ///   a deduplicated diagnostic via [`Runtime::portal_warnings`](crate::Runtime::portal_warnings)
    ///   without panicking or dropping focus.
    ///
    /// Calling `.portal(...)` multiple times on the same element mounts each overlay in
    /// declaration order (for example, a dismiss scrim followed by a popover surface).
    pub fn portal(mut self, target: impl Into<OverlayTarget>, content: El) -> Self {
        note_portal_seen();
        self.flags.set(crate::el::ElFlags::HAS_PORTAL, true);
        self.cold_mut().portal_mut().portals.push(PortalEntry {
            target: target.into(),
            content,
        });
        self
    }

    /// Assigns an explicit [`EscapeBand`] dismissal precedence to this element.
    ///
    /// On an [`El::on_escape`] or [`El::modal`] surface, higher [`EscapeBand::rank`] dismisses
    /// first, with ties broken by topmost paint/tree order (modal stacking itself follows logical
    /// nesting and paint order). On an [`El::overlay_target`] host (or any container), sets the
    /// default band inherited by descendant and portaled surfaces unless they specify their own
    /// [`El::escape_band`]. When an `OverlayTarget` is unbanded, portaled surfaces fall back to
    /// their logical owner's enclosing band.
    pub fn escape_band(mut self, band: EscapeBand) -> Self {
        self.cold_mut().portal_mut().escape_band = Some(band);
        self
    }
}
