//! Retained node, inherited paint state, scroll, growth stack and frame stats types.
use super::*;

mod flags;
mod node_cold;
mod node_pack;
mod tables;
mod tree_state;

pub(crate) use flags::NodeFlags;
pub(crate) use node_cold::{NodeCold, NodeRare};
pub(crate) use node_pack::{NodePath, NodeText, ParentIdx};
pub(crate) use tables::NodeTables;
pub(crate) use tree_state::TreeState;
pub(in crate::runtime) use tree_state::{HitGeomMeta, InputIndices};

/// A node's place under a growth stack's row. The row's height carries vertical motion there.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum RowLayout {
    /// Not inside a growth row.
    Free,
    /// Inside one: layout snaps.
    Snaps,
    /// Inside one under `El::animate_layout`: x and width spring, y and height snap.
    Horizontal,
}

/// Authored placeholder preserved once `LiveText` overwrites `TextSpec::content`, so layout
/// re-measures (window resize, memo reuse, virtual remount) keep the reserved placeholder box
/// instead of measuring the current live string.
#[derive(Clone)]
pub(in crate::runtime) struct LivePlaceholder {
    /// Cased authored placeholder string (matching `TextSpec::content` before latching).
    pub(in crate::runtime) content: String,
    /// Placeholder `TextSpec::shape` key at the flattened scale.
    pub(in crate::runtime) shape: Option<(u32, u64)>,
    /// Authored placeholder `inline_boxes` (empty when the text has no `El::inline` children).
    pub(in crate::runtime) inline_boxes: Vec<crate::text::InlineBoxRun>,
    /// Cached unwrapped `(scale_bits, text_epoch, width, height)` in logical points for `!spec.wrap`.
    pub(in crate::runtime) single_line_size: Option<(u32, u64, f32, f32)>,
    /// Cached first-line baseline offset from the layout top edge in logical points matching
    /// `single_line_size`.
    pub(in crate::runtime) single_line_baseline: Option<f32>,
}

#[derive(Clone)]
pub(crate) struct Node {
    pub id: NodeId,
    pub path: NodePath,
    /// Boxed text spec, shaped layout and text epoch (allocated only on text nodes).
    pub(super) text_node: Option<Box<NodeText>>,
    pub(crate) handlers: crate::cold::Cold<crate::el::Handlers>,
    pub(super) cold: crate::cold::Cold<NodeCold>,
    pub vis: Visual,
    /// Layout target in root space: x0, y0, x1, y1 in points.
    pub target: [f32; 4],
    /// Layout target in parent space.
    pub local: MRect,
    pub(super) taffy: SlotId,
    /// A new one each time it's built from its element; a node a region keeps keeps it
    /// (`paint_keep`).
    pub(super) epoch: u32,
    /// Bit-packed booleans and tiny enums (`NodeFlags`).
    pub(super) flags: NodeFlags,
    /// Compact 4-byte optional parent index into `TreeState::nodes`.
    pub(super) parent_idx: ParentIdx,
    /// Compact 1-byte accessible role tag (`RoleTag::CUSTOM` reads `NodeCold::custom_role`).
    pub(super) role_tag: crate::el::RoleTag,
    pub(crate) vis_flags: crate::el::VisualFlags,
    /// Inside an `El::hidden(true)` subtree (this element or an ancestor).
    pub(crate) hidden: bool,
    /// Inside an `El::inert` subtree (this element or an ancestor, including hidden subtrees).
    pub(crate) inert: bool,
    /// The direction it lays out in (`El::dir`, its own or inherited): right to left, its
    /// children's x mirror inside it and its inset's sides swap.
    pub(crate) flow: crate::el::Flow,
    /// Per-tree table index for inherited `El::hover_motion_within` (`0` = none, `255` =
    /// `NodeRare::hover_within_overflow`).
    pub(super) hover_within_idx: u8,
    /// Per-tree table index for inherited layout spring (`0` = `tok::motion::DEFAULT`, `1` =
    /// `Spring::NONE`, `255` = `NodeRare::motion_overflow`).
    pub(super) motion_idx: u8,
    /// Per-tree table index for padding + border inset (`0` = `[0.0; 4]`, `255` =
    /// `NodeRare::inset_overflow`).
    pub(super) inset_idx: u8,
}

// Keep `Node` packed at 144 bytes on 64-bit (down from 192 B, saving 48 B per node across
// both ping-pong `Vec<Node>` buffers `nodes` and `spare_nodes`).
#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Node>() == 144);

impl std::ops::Deref for Node {
    type Target = NodeCold;
    #[inline(always)]
    fn deref(&self) -> &NodeCold {
        &self.cold
    }
}

impl Node {
    #[inline]
    pub(super) fn cold_mut(&mut self) -> &mut NodeCold {
        &mut self.cold
    }

    /// Relocated inline portal metadata when this node is an [`El::portal`](crate::El::portal) root.
    #[inline]
    pub(crate) fn portal_meta(&self) -> Option<&crate::el::PortalMeta> {
        self.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.portal.as_deref()).and_then(|p| p.meta.as_ref())
    }

    /// Full logical owner path when this node is a relocated [`El::portal`](crate::El::portal) root.
    #[inline]
    pub(crate) fn portal_owner_path(&self) -> Option<&str> {
        self.portal_meta().map(|m| m.owner_path.as_ref())
    }

    /// Whether one or more [`El::portal`](crate::El::portal) attachments were authored on this node.
    #[inline]
    pub(crate) fn owns_portal(&self) -> bool {
        self.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.portal.as_deref()).is_some_and(|p| p.owns_portal)
    }

    /// Whether this node participates in portal ownership, target hosting, or relocated root state.
    #[inline]
    pub(crate) fn has_portal_state(&self) -> bool {
        self.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.portal.as_deref()).is_some_and(|p| {
            p.owns_portal || p.overlay_target.is_some() || p.meta.is_some()
        })
    }

    /// Whether this node is a relocated portal root with visible surface paint or interactive hit
    /// semantics (transparent full-window layout wrappers return `false` so they do not steal wheel
    /// scrolling or swallow modal outside-click dismissal).
    #[inline]
    pub(crate) fn is_portal_surface(&self) -> bool {
        self.portal_meta().is_some()
            && !self.above.as_ref().is_some_and(|a| a.backdrop)
            && (self.vis_flags.hit()
                || self.vis.fill.a > 0.0
                || self.vis.border_width() > 0.0
                || self.cold.get().and_then(|c| c.rare.get()).is_some_and(|r| r.material.is_some())
                || self.vis.cold.get().is_some_and(|v| {
                    v.gradient.is_some()
                        || v.radial.is_some()
                        || v.pixels.is_some()
                        || v.surface.is_some()
                        || v.shape.is_some()
                        || v.shape_builder.is_some()
                })
                || self.handlers.get().is_some_and(crate::el::Handlers::takes_hit)
                || self.focus.get().is_some_and(|f| f.enabled))
    }

    /// Whether a live `Rect` binding (`El::live_rect`) owns this node's scene frame.
    #[inline]
    pub(super) fn has_live_rect(&self) -> bool {
        self.cold.get().and_then(|c| c.rare.get()).is_some_and(|r| r.live.iter().any(|b| b.property == crate::live::Property::Rect))
    }

    #[inline]
    pub(super) fn clear_run_layout(&mut self) {
        if self.cold.get().and_then(|c| c.rare.get()).is_some_and(|r| r.run_layout.is_some()) {
            self.cold_mut().rare_mut().run_layout = None;
        }
    }

    #[inline]
    pub(super) fn clear_tabular_layout(&mut self) {
        if self.cold.get().and_then(|c| c.rare.get()).is_some_and(|r| r.tabular_layout.is_some()) {
            self.cold_mut().rare_mut().tabular_layout = None;
        }
    }

    #[inline]
    pub(super) fn set_elided(&mut self, elided: Option<Elision>) {
        if elided.is_some() || self.cold.get().is_some_and(|c| c.elided.is_some()) {
            self.cold_mut().elided = elided;
        }
    }

    #[inline]
    pub(super) fn input_mut(&mut self) -> Option<&mut InputSpec> {
        if self.cold.get().and_then(|c| c.rare.get()).is_some_and(|r| r.input.is_some()) {
            self.cold_mut().rare_mut().input.as_deref_mut()
        } else {
            None
        }
    }

    #[inline(always)] pub(super) const fn in_row(&self) -> RowLayout { self.flags.in_row() }
    #[cfg(test)]
    #[inline(always)] pub(super) fn set_in_row(&mut self, row: RowLayout) { self.flags.set_in_row(row); }
    #[inline(always)] pub(super) const fn width_leads(&self) -> bool { self.flags.has(NodeFlags::WIDTH_LEADS) }
    #[inline(always)] pub(super) const fn instant_changes(&self) -> bool { self.flags.has(NodeFlags::INSTANT_CHANGES) }
    #[inline(always)] pub(super) const fn animated_changes(&self) -> bool { self.flags.has(NodeFlags::ANIMATED_CHANGES) }
    #[inline(always)] pub(super) const fn instant_entrances(&self) -> bool { self.flags.has(NodeFlags::INSTANT_ENTRANCES) }
    #[inline(always)] pub(super) const fn streaming(&self) -> bool { self.flags.has(NodeFlags::STREAMING) }
    #[inline(always)] pub(super) const fn whole(&self) -> bool { self.flags.has(NodeFlags::WHOLE) }
    #[inline(always)] pub(crate) const fn directed(&self) -> bool { self.flags.has(NodeFlags::DIRECTED) }
    #[inline(always)] pub(crate) const fn pin(&self) -> crate::el::Pin { self.flags.pin() }
    #[inline(always)] pub(super) const fn scale_track(&self) -> bool { self.flags.has(NodeFlags::SCALE_TRACK) }
    #[inline(always)] pub(super) fn set_scale_track(&mut self, on: bool) { self.flags.set(NodeFlags::SCALE_TRACK, on); }
    #[inline(always)] pub(super) const fn group_fade(&self) -> bool { self.flags.has(NodeFlags::GROUP_FADE) }
    #[inline(always)] pub(super) fn set_group_fade(&mut self, on: bool) { self.flags.set(NodeFlags::GROUP_FADE, on); }
    #[inline(always)] pub(super) const fn virtual_mount(&self) -> bool { self.flags.has(NodeFlags::VIRTUAL_MOUNT) }
    #[inline(always)] pub(super) fn set_virtual_mount(&mut self, on: bool) { self.flags.set(NodeFlags::VIRTUAL_MOUNT, on); }
    #[inline(always)] pub(super) const fn virtual_list(&self) -> bool { self.flags.has(NodeFlags::VIRTUAL_LIST) }
    #[inline(always)] pub(super) const fn virtual_items(&self) -> bool { self.flags.has(NodeFlags::VIRTUAL_ITEMS) }
    #[inline(always)] pub(super) const fn selection_group(&self) -> bool { self.flags.has(NodeFlags::SELECTION_GROUP) }
    #[inline(always)] pub(super) const fn window_drag(&self) -> crate::el::WindowDrag { self.flags.window_drag() }
    #[inline(always)] pub(super) const fn ime_cursor(&self) -> bool { self.flags.has(NodeFlags::IME_CURSOR) }
    #[inline(always)] pub(crate) fn key(&self) -> Option<&str> { self.cold.get().and_then(|c| c.key.as_deref()) }
    #[inline(always)] pub(super) const fn ime_option_as_alt(&self) -> crate::OptionAsAlt { self.flags.ime_option_as_alt() }
    #[inline(always)] pub(super) fn ime_purpose(&self) -> crate::ImePurpose { self.cold.ime_purpose }
    #[inline(always)] pub(crate) const fn selection_off(&self) -> bool { self.flags.has(NodeFlags::SELECTION_OFF) }
    #[inline(always)] pub(in crate::runtime) fn set_selection_off(&mut self, on: bool) { self.flags.set(NodeFlags::SELECTION_OFF, on); }
    #[inline(always)] pub(super) const fn in_flow(&self) -> bool { self.flags.has(NodeFlags::IN_FLOW) }
    #[inline(always)] pub(in crate::runtime) const fn has_table_overflow(&self) -> bool {
        self.motion_idx == NodeTables::OVERFLOW
            || self.hover_within_idx == NodeTables::OVERFLOW
            || self.inset_idx == NodeTables::OVERFLOW
    }
    #[inline(always)] pub(in crate::runtime) const fn has_zero_inset(&self) -> bool {
        self.inset_idx == NodeTables::ZERO_INSET
    }
    #[inline] pub(in crate::runtime) fn clear_inset(&mut self) {
        if self.inset_idx == NodeTables::OVERFLOW
            && let Some(r) = self.cold.get_mut_if_some().and_then(|c| c.rare.get_mut_if_some())
        {
            r.inset_overflow = None;
        }
        self.inset_idx = NodeTables::ZERO_INSET;
    }
    #[inline] pub(in crate::runtime) fn copy_inset_from(&mut self, other: &Self) {
        if other.inset_idx == NodeTables::OVERFLOW {
            let val = other.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.inset_overflow);
            self.cold_mut().rare_mut().inset_overflow = val;
        } else if self.inset_idx == NodeTables::OVERFLOW
            && let Some(r) = self.cold.get_mut_if_some().and_then(|c| c.rare.get_mut_if_some())
        {
            r.inset_overflow = None;
        }
        self.inset_idx = other.inset_idx;
    }
    #[inline] pub(in crate::runtime) fn same_inset_bits(&self, other: &Self) -> bool {
        if self.inset_idx != other.inset_idx {
            return false;
        }
        if self.inset_idx == NodeTables::OVERFLOW {
            let a = self.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.inset_overflow).unwrap_or([0.0; 4]);
            let b = other.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.inset_overflow).unwrap_or([0.0; 4]);
            a.map(f32::to_bits) == b.map(f32::to_bits)
        } else {
            true
        }
    }
    #[inline] pub(in crate::runtime) fn same_motion(&self, other: &Self) -> bool {
        if self.motion_idx != other.motion_idx {
            return false;
        }
        if self.motion_idx == NodeTables::OVERFLOW {
            let a = self.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.motion_overflow);
            let b = other.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.motion_overflow);
            a == b
        } else {
            true
        }
    }
    #[inline] pub(in crate::runtime) fn same_hover_within(&self, other: &Self) -> bool {
        if self.hover_within_idx != other.hover_within_idx {
            return false;
        }
        if self.hover_within_idx == NodeTables::OVERFLOW {
            let a = self.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.hover_within_overflow.as_deref());
            let b = other.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.hover_within_overflow.as_deref());
            a == b
        } else {
            true
        }
    }
    #[inline(always)] pub(super) const fn collapsing(&self) -> bool { self.flags.has(NodeFlags::COLLAPSING) }
    /// Effective rectangular clip axes for children (`None` when neither clipped nor scrollable).
    /// Scroll viewports always clip both axes to their viewport rect.
    #[inline(always)]
    pub(crate) fn clip_axes(&self) -> Option<crate::el::ClipAxes> {
        if self.scroll.is_some() {
            Some(crate::el::ClipAxes::Both)
        } else if self.vis.clip.is_some() {
            Some(self.vis.clip_axes)
        } else {
            None
        }
    }
    /// Axes intersected into the child clip rect inside paint walks (a collapsing node clips both
    /// axes even when its resting clip is single-axis).
    #[inline(always)]
    pub(crate) fn child_clip_axes(&self) -> crate::el::ClipAxes {
        if self.collapsing() || self.scroll.is_some() {
            crate::el::ClipAxes::Both
        } else {
            self.vis.clip_axes
        }
    }
    #[inline(always)]
    pub(crate) fn clips_both_axes(&self) -> bool {
        self.clip_axes() == Some(crate::el::ClipAxes::Both)
    }
    #[inline(always)]
    pub(crate) fn clips_y(&self) -> bool {
        self.clip_axes().is_some_and(crate::el::ClipAxes::y)
    }
    #[inline(always)] pub(super) fn set_collapsing(&mut self, on: bool) { self.flags.set(NodeFlags::COLLAPSING, on); }
    #[inline(always)] pub(super) const fn rebuilt(&self) -> bool { self.flags.has(NodeFlags::REBUILT) }
    #[inline(always)] pub(super) const fn repainted(&self) -> bool { self.flags.has(NodeFlags::REPAINTED) }
    #[inline(always)] pub(super) fn clear_repainted(&mut self) { self.flags.set(NodeFlags::REPAINTED, false); }
    #[inline(always)] pub(super) fn clear_commit_marks(&mut self) { self.flags.clear_commit_marks(); }
    #[inline(always)] pub(in crate::runtime) const fn freeze_while_selected(&self) -> bool { self.flags.has(NodeFlags::FREEZE_WHILE_SELECTED) }
    #[inline(always)] pub(in crate::runtime) const fn in_secure(&self) -> bool { self.flags.has(NodeFlags::IN_SECURE) }

    /// Zero-allocation placeholder left in `self.nodes` when a committing pass moves a
    /// `same_path` memo-reused node into the new `nodes` slice. Retains the last commit's
    /// identity, parent index, geometry and track flags that `apply` and retry restoration read.
    pub(super) fn moved_stub(old: &Self) -> Self {
        Node {
            id: old.id,
            path: NodePath::empty(),
            text_node: None,
            handlers: Default::default(),
            cold: Default::default(),
            vis: Visual::default(),
            target: old.target,
            local: old.local,
            taffy: old.taffy,
            epoch: 0,
            flags: NodeFlags::moved_stub(old.flags),
            parent_idx: old.parent_idx,
            role_tag: crate::el::RoleTag::GROUP,
            vis_flags: crate::el::VisualFlags::default(),
            hidden: old.hidden,
            inert: false,
            flow: old.flow,
            hover_within_idx: NodeTables::NO_HOVER_WITHIN,
            motion_idx: if old.motion_idx == NodeTables::OVERFLOW { NodeTables::DEFAULT_MOTION } else { old.motion_idx },
            inset_idx: if old.inset_idx == NodeTables::OVERFLOW { NodeTables::ZERO_INSET } else { old.inset_idx },
        }
    }

    /// Its hover track's curves: its own explicit `El::hover_motion`, else the inherited
    /// `El::hover_motion_within` pair, else a theme/token default (`El::token_hover_motion`).
    #[inline]
    pub(super) fn hover_motion(&self, tables: &NodeTables) -> Option<(Anim, Anim)> {
        tables.node_hover_motion(self)
    }

    #[inline]
    pub(crate) fn is_moved_stub(&self) -> bool {
        self.flags.has(NodeFlags::MOVED_STUB)
    }

    #[inline]
    pub(crate) fn epoch(&self) -> u32 {
        self.epoch
    }

    #[inline]
    pub(crate) fn has_live_range(&self) -> bool {
        self.cold.get().and_then(|c| c.rare.get()).is_some_and(|r| {
            r.live.iter().any(|b| b.property == crate::live::Property::RangeValue)
        })
    }

    #[inline]
    pub(crate) fn has_help_cut_target(&self) -> bool {
        self.cold.get().is_some_and(|c| c.help_cut && c.rare.get().is_some_and(|r| r.help_cut_target.is_some()))
    }

    #[inline]
    pub(crate) fn has_live_geometry(&self) -> bool {
        self.cold.get().and_then(|c| c.rare.get()).is_some_and(|r| {
            r.live.iter().any(|b| {
                !b.property.is_color()
                    && !matches!(
                        b.property,
                        crate::live::Property::Blur
                            | crate::live::Property::MotionBlur
                            | crate::live::Property::MotionBlurAffine
                            | crate::live::Property::Trim
                            | crate::live::Property::RangeValue
                            | crate::live::Property::IconProgress
                            | crate::live::Property::Opacity
                    )
            })
        })
    }

    /// Whether this node sets `El::aspect_fit` or a fitted anchored overlay (`anchored_fit`).
    #[inline]
    pub(crate) fn has_aspect_or_above_fit(&self) -> bool {
        self.cold.get().and_then(|c| c.rare.get()).is_some_and(|r| {
            r.aspect_fit.is_some() || r.above.as_ref().is_some_and(|a| a.fit)
        })
    }

    /// Whether its text is a secret: marked secure, redacted, or a secure field.
    pub(crate) fn is_secure(&self) -> bool {
        self.cold.get().is_some_and(|c| c.a11y.secure)
            || self.text().is_some_and(|t| t.redacted)
            || self.input.as_ref().is_some_and(|i| i.edit.is_secure())
    }
    /// Whether a press, hover or drag can go to this node itself.
    pub(super) fn has_primary_handler(&self) -> bool {
        self.handlers.get().is_some_and(crate::el::Handlers::has_primary)
    }
    /// Whether `selector` names this node, as `Cx::layout` reads it: its key, its full path, or
    /// a key path such as `msg-42/body` (see `flight::selects`).
    pub(crate) fn named(&self, selector: &str) -> bool {
        self.path == selector || crate::flight::selects(selector, &self.path, self.key.as_deref())
    }
}

/// What kept a frame animating, as bits in traces (`quality.why`).
pub(crate) struct AnimSource;

impl AnimSource {
    pub const TRACKS: u16 = 1;
    pub const GROWTH: u16 = 2;
    pub const SCROLL: u16 = 4;
    pub const REVEAL: u16 = 8;
    pub const LOOP: u16 = 16;
    pub const SCALE_SETTLE: u16 = 32;
    pub const VIDEO: u16 = 64;
    pub const TEXT_FLIGHT: u16 = 128;
    pub const LIVE: u16 = 256;
    pub const VIRTUAL_FILL: u16 = 512;
    pub const TEXT_FILL: u16 = 1024;
    pub const ICON_ANIM: u16 = 2048;
    pub const SHADER_CLOCK: u16 = 4096;
    pub const CARET_PULSE: u16 = 8192;
    pub const NAMES: [&'static str; 14] =
        ["tracks", "growth", "scroll", "reveal", "loop", "scale-settle", "video", "text-flight", "live", "virtual-fill", "text-fill", "icon-anim", "shader-clock", "caret-pulse"];

    pub fn names(bits: u16) -> Vec<&'static str> {
        Self::NAMES.iter().enumerate().filter(|(i, _)| bits & (1 << i) != 0).map(|(_, n)| *n).collect()
    }
}

/// Where a glide goes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum GlideTo {
    /// The content's bottom, as it moves (`Tx::scroll_to_bottom`).
    Bottom,
    /// An offset an app or a reveal asked for (`Tx::scroll_to`), while the content reaches it.
    Offset(f64),
    /// Like [`Self::Offset`], but keeps a `stick_bottom` viewport detached if landing clamps to
    /// the bottom (from a reveal composed with `Tx::release_stick_bottom`).
    OffsetDetached(f64),
    /// The end a growth stack shrinks to under a reader who scrolled up (`ease_to_shrunk_end`),
    /// retargeted as its rows move.
    ShrunkEnd(f64),
    /// Analytic fling/release settle glide onto a CSS Scroll Snap target (`runtime/scroll/snap.rs`).
    Snap(f64),
}

impl GlideTo {
    /// The offset it heads for, `None` for the bottom.
    pub(super) fn offset(self) -> Option<f64> {
        match self {
            GlideTo::Bottom => None,
            GlideTo::Offset(to) | GlideTo::OffsetDetached(to) | GlideTo::ShrunkEnd(to) | GlideTo::Snap(to) => Some(to),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ScrollState {
    pub(crate) offset: f64,
    /// What moves it, with the hand's latches for this frame (`runtime/scroll/mode.rs`).
    pub(super) mode: ScrollMode,
    pub(crate) max: f64,
    /// At-bottom state last sent to `El::on_at_bottom`.
    pub(super) at_bottom: Option<bool>,
    /// State last sent to `El::on_far_from_bottom`.
    pub(super) far_from_bottom: Option<bool>,
    /// Whether the last frame drew the content's bottom on the viewport's (see `stuck_offset`).
    pub(super) held: bool,
    /// Content shrank out from under a reader who had scrolled up, clamping them to its new
    /// end: they stay there without following it until a hand or a glide moves them.
    pub(super) let_down: bool,
    /// The horizontal offset the last frame drew the content at, in points.
    pub(crate) drawn_x: f32,
    /// Where it drew the vertical offset, and the pinned end's hold (`scroll_drawn`).
    pub(crate) drawn: PixelHold,
    /// Reflow and virtual-window sub-pixel phase absorbed into `offset` so stationary rows keep
    /// their pixel-snap phase across resize/reflow commits (`scroll_drawn::SnapPhase`).
    pub(super) snap_phase: SnapPhase,
    /// Room freed under a pinned growth stack, held under its last row (see `step_slack`).
    pub(super) slack: scroll_bottom::Slack,
    /// The horizontal axis of `El::scroll_x` and `El::scroll_xy`; all zero on a vertical one.
    pub(crate) x: AxisScroll,
    /// What `El::on_scroll_offset` has been told, and which handler heard it
    /// (`runtime/scroll/watch.rs`).
    pub(super) watch: super::scroll_watch::Watch,
    /// Declarative scroll-chrome delivery state (`runtime/scroll/watch.rs`).
    pub(super) chrome_watch: super::scroll_watch::ChromeWatch,
    /// The spring `Tx::scroll_to_with` gave the running glide, on both axes; `GLIDE` when none.
    pub(super) spring: Option<rune_motion::Spring>,
    /// An app's instant scroll (`Tx::scroll_to_instant` and the like) landed less than
    /// `scroll_nudge::NUDGE_HOLD` ago, so content moved under a still pointer and hover waits
    /// for it to pass while the app steps its own glide frame by frame
    /// (`runtime/input/hover.rs`).
    pub(super) nudge: scroll_nudge::Nudge,
    /// A hand scroll (wheel, trackpad pan, notch ease, fling coast, or snap settling one) moved
    /// this viewport less than `scroll_nudge::HAND_HOLD` ago: leaves land as content scrolls off
    /// a still pointer, while entries wait for the scroll to pause (`runtime/input/hover.rs`).
    pub(super) hand: scroll_nudge::Nudge,
    /// One-shot per-key disarm state for `El::stick_bottom_stop_at` (`runtime/scroll/stop.rs`).
    pub(super) stop: super::scroll::stop::StopState,
    /// Retained CSS Scroll Snap target and settle-report state (`runtime/scroll/snap.rs`).
    pub(super) snap: super::scroll::snap::SnapState,
}

/// What moves a viewport's horizontal offset, one motion at a time.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum XMotion {
    /// Where a hand, an app or a motion left it.
    #[default]
    Rest,
    /// Coasting from a fling or a touch at `v` points a second, decaying.
    Momentum(f32),
    /// Gliding on a spring (`ScrollState::glide_spring`) at `v` points a second to `aim`
    /// (`Tx::scroll_to` / `Tx::scroll_to_with_hand`).
    Glide { v: f32, aim: f64, direct: bool, snap: bool },
    /// Easing to where a notched mouse wheel sent it (`runtime/scroll/wheel.rs`).
    Wheel(scroll_wheel::WheelEase),
}

/// A scroll viewport's horizontal offset, motion and limit (points).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct AxisScroll {
    pub(crate) offset: f64,
    pub(super) motion: XMotion,
    pub(crate) max: f64,
    /// The viewport's flow (`El::dir`): right to left, its content starts at its right edge and
    /// `offset` counts how far it moved right, uncovering what is to the left.
    pub(super) flow: crate::el::Flow,
}

impl AxisScroll {
    /// How far left the content draws, in points: `offset`, or less it in a right-to-left
    /// viewport.
    pub(in crate::runtime) fn shift(&self) -> f64 {
        match self.flow { crate::el::Flow::Ltr => self.offset, crate::el::Flow::Rtl => -self.offset }
    }

    /// `delta` points of physical movement (positive moving content right) as a change of
    /// `offset`.
    pub(crate) fn toward(&self, delta: f64) -> f64 {
        match self.flow { crate::el::Flow::Ltr => -delta, crate::el::Flow::Rtl => delta }
    }

    /// Its momentum (points a second), 0 unless coasting.
    pub(super) fn coast(&self) -> f32 {
        match self.motion { XMotion::Momentum(v) => v, _ => 0.0 }
    }

    /// A glide or a wheel's ease moves it on its own.
    pub(super) fn carried(&self) -> bool {
        matches!(self.motion, XMotion::Glide { .. } | XMotion::Wheel(_))
    }

    /// Coasting at `v` from here; at 0 a coast stops, and a glide or a wheel's ease runs on.
    pub(super) fn set_coast(&mut self, v: f32) {
        if v != 0.0 { self.motion = XMotion::Momentum(v); } else if matches!(self.motion, XMotion::Momentum(_)) { self.motion = XMotion::Rest; }
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct Stack {
    /// Row ids in presented order, including rows still closing after removal.
    pub(super) order: Vec<NodeId>,
    /// Removed rows: when their space starts closing.
    pub(super) closing: HashMap<NodeId, f64>,
    /// Last known target top (container-relative) per row, for rows that left.
    pub(super) tops: HashMap<NodeId, f32>,
    pub(super) pad_top: f32,
    pub(super) pad_bottom: f32,
    pub(super) gap: f32,
    pub(super) width: f32,
    /// A width change the rows still wait out (heights it defers go in `pending_heights`).
    pub(super) width_hold: WidthHold,
    pub(super) pending_heights: HashMap<NodeId, f32>,
    /// The window size at the last commit.
    pub(super) window: (f32, f32),
    /// The list viewport in the last layout, apart from the window (e.g. above a dock).
    pub(super) viewport_height: f32,
    pub(super) handoff: row_reorder::handoff::Handoff,
    /// How far its rows grew (positive steps only) this frame.
    pub(super) grown: f32,
    /// Whether any row in the stack still has height left to grow.
    pub(crate) growing: bool,
    /// Whether any row in the stack is still animating.
    pub(crate) moving: bool,
    pub(super) reorder: row_reorder::Reorder,
    pub(super) seams: Vec<row_reorder::joined::Seam>,
    pub(super) slides: content_slide::ContentSlides,
    /// Fold rows opening or shutting together as one block.
    pub(super) runs: Vec<growth_runs::GrowthRun>,
}

/// A growth stack whose width changed: its rows measure at the new width at once, but their
/// new heights wait until the width is stable, and a streaming row shrinks only a while after.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum WidthHold {
    #[default]
    Off,
    /// Heights wait until `until`; a streaming row may shrink from `shrink_from`.
    Rewrap { until: f64, shrink_from: f64 },
}

impl WidthHold {
    /// Seconds new heights wait after a width change.
    const HOLD: f64 = 0.12;
    /// Seconds a streaming row keeps its height after a width change before it may shrink.
    const SHRINK: f64 = 0.4;

    /// The width changed at `now`.
    pub(super) fn rewrap(now: f64) -> WidthHold {
        WidthHold::Rewrap { until: now + Self::HOLD, shrink_from: now + Self::SHRINK }
    }

    /// Whether a height set at `at` waits for the width to settle.
    pub(super) fn defers(self, at: f64) -> bool {
        matches!(self, WidthHold::Rewrap { until, .. } if at < until)
    }

    /// Whether a streaming row may shrink at `now`.
    pub(super) fn may_shrink(self, now: f64) -> bool {
        !matches!(self, WidthHold::Rewrap { shrink_from, .. } if now < shrink_from)
    }
}

/// What a press on a window drag region asks the shell to do, synchronously in that press.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TitlebarAction {
    /// Move the window with the pointer (the system tracks the drag).
    Drag,
    /// The titlebar double-click action (zoom, minimise or nothing, per system setting).
    DoubleClick,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct FrameStats {
    /// View commits run since the runtime started (always equals `rebuilds + relayouts + remounts`).
    /// In debug builds, one self-check commit runs a quarter second after the last commit on the
    /// next event whose handler called [`Tx::live_only`](crate::Tx::live_only) unless
    /// [`Runtime::check_live_only`](crate::Runtime::check_live_only)`(false)` was called (release
    /// builds never check), so a test counting commits turns the check off.
    pub commits: u64,
    /// Commits that ran the app's `view` function (including any relayout or remount that fell
    /// back to a full rebuild).
    pub rebuilds: u64,
    /// Commits that reused the last tree and only re-ran layout (e.g. a window resize with
    /// unchanged state).
    pub relayouts: u64,
    /// Commits that reused the last tree and only remounted entering `virtual_rows` /
    /// `virtual_items` windows without running `view`.
    pub remounts: u64,
    pub layout_nodes: usize,
    /// Total live layout nodes (`nodes.len()`) in the most recent committed measurement pass.
    pub layout_total_nodes: usize,
    /// Taffy cache-miss solver evaluations summed across all actual solver passes in the most
    /// recent commit (multi-pass solves, trailing/inline solves, retries, and fallbacks included).
    pub layout_solver_visits: usize,
    /// Nodes placed from Taffy `BoxLayout` geometry summed across all placement passes in the
    /// most recent commit (excluding untouched exterior span carries).
    pub layout_placed_nodes: usize,
    /// Text-bearing nodes visited by the post-placement text-layout sweep summed across all
    /// passes in the most recent commit (excluding untouched exterior kept text spans).
    pub layout_text_visited_nodes: usize,
    /// Canonical layout commit kind of the most recent committed measurement pass (`"rebuild"`,
    /// `"relayout"`, `"remount_full"`, `"remount_bounded"`, or `"retained"`).
    pub layout_commit_kind: Option<&'static str>,
    /// Cumulative `CommitKind::Remount` commits solved strictly inside an eligible fixed-scrollport
    /// `LayoutBoundary` without dirtying or solving exterior ancestors.
    pub bounded_remounts: u64,
    /// Remounts blocked from `LayoutBoundary` due to `!= 1` virtual-rows plan, `virtual_items`,
    /// or sibling/nested virtual containers.
    pub remount_blocked_multi_or_items: u64,
    /// Remounts blocked from `LayoutBoundary` due to content-sizing windows, unsupported layout
    /// engines, or font/image/scale epoch drift.
    pub remount_blocked_sizing_or_epoch: u64,
    /// Remounts blocked from `LayoutBoundary` due to a horizontal list, root scrollport, X-axis
    /// scrolling, unclipped overflow, or non-zero scrollbar gutter.
    pub remount_blocked_scrollport: u64,
    /// Remounts blocked from `LayoutBoundary` due to non-invariant scrollport border-box style,
    /// flex grow/shrink, baseline propagation, or intrinsic/grid ancestor coupling.
    pub remount_blocked_boundary_style: u64,
    /// Remounts blocked from `LayoutBoundary` due to sticky/pinned headers, escaping out-of-flow
    /// descendants, anchored overlays, portals, `span_y_of`, `aspect_fit`, or trailing inline boxes.
    pub remount_blocked_interior_hazard: u64,
    /// Remounts blocked from `LayoutBoundary` due to layout reads, exterior anchors/`span_y_of`,
    /// nested scrolls, active selection/IME/focus relocation, or active motion crossing the boundary.
    pub remount_blocked_cross_boundary: u64,
    /// Remounts whose speculative subtree solve was rejected before publish (e.g. synchronous
    /// mid-pass font-epoch advance or boundary box drift) and fell back to a full-root solve.
    pub remount_blocked_post_check: u64,
    pub glyphs: usize,
    pub shaped: u32,
}

impl FrameStats {
    /// Total `CommitKind::Remount` commits that fell back to a full-root solve across all
    /// `LayoutBoundary` blocker categories.
    #[inline]
    pub const fn remount_boundary_blocked_total(&self) -> u64 {
        self.remount_blocked_multi_or_items
            + self.remount_blocked_sizing_or_epoch
            + self.remount_blocked_scrollport
            + self.remount_blocked_boundary_style
            + self.remount_blocked_interior_hazard
            + self.remount_blocked_cross_boundary
            + self.remount_blocked_post_check
    }

    #[inline]
    pub(crate) fn reset_layout_pass(&mut self) {
        self.layout_total_nodes = 0;
        self.layout_solver_visits = 0;
        self.layout_placed_nodes = 0;
        self.layout_text_visited_nodes = 0;
        self.layout_commit_kind = None;
    }
}
#[cfg(test)]
#[path = "width_hold_tests.rs"]
mod width_hold_tests;
