//! Retained node, inherited paint state, scroll, growth stack and frame stats types.
use super::*;

mod flags;
mod node_pack;
mod tree_state;

pub(crate) use flags::NodeFlags;
pub(crate) use node_pack::{NodePath, NodeText, ParentIdx};
pub(crate) use tree_state::TreeState;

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

/// Rarely set per-node metadata, motion overrides, accessibility, live bindings and container
/// specs, kept behind `Cold<NodeCold>` so `Node` fits in 192 bytes (three cache lines).
#[derive(Clone)]
pub(crate) struct NodeCold {
    /// Non-canonical role name read when `Node::role_tag == RoleTag::CUSTOM`.
    pub(super) custom_role: Option<&'static str>,
    /// Where `text_layout` cut the text for `El::truncate` and its kin.
    pub(crate) elided: Option<Elision>,
    pub(crate) input: Option<Box<InputSpec>>,
    pub(crate) focus: crate::cold::Cold<crate::el::FocusSpec>,
    /// `El::scale`: a factor on the element's own scale, springing on `P_SCALE`.
    pub(super) static_scale: f32,
    /// `El::time_scale`: this element's own factor; the scene multiplies ancestors' in.
    pub(super) time_scale: f32,
    pub trace_name: Option<&'static str>,
    pub trace_namespace: Option<(&'static str, &'static str)>,
    pub(super) ride_bottom: Option<f32>,
    pub label: Option<std::borrow::Cow<'static, str>>,
    pub(super) live: Vec<crate::live::Bound>,
    /// The run a cell measures and draws from (see `El::advance_in`).
    pub(super) run_layout: Option<Rc<crate::text::RunLayout>>,
    /// Verified tabular-digit glyph substitution for a single-line `LiveText` node.
    pub(super) tabular_layout: Option<Rc<crate::text::TabularGlyphs>>,
    pub(super) live_text_seen: Option<u128>,
    /// Authored placeholder preserved once `LiveText` overwrites `TextSpec::content`, so layout
    /// re-measures keep the reserved placeholder size.
    pub(super) live_placeholder: Option<Box<LivePlaceholder>>,
    pub(super) looping: Option<Box<rune_motion::LoopSpec>>,
    pub(super) loop_times: Option<u32>,
    pub(super) frame_motion: Option<Box<rune_motion::Anim>>,
    pub(super) opacity_motion: Option<Box<rune_motion::Anim>>,
    pub(super) lead: Option<(Spring, Spring)>,
    pub(super) transition: Option<Box<Transition>>,
    pub(super) transition_motion: Option<Box<(rune_motion::Anim, rune_motion::Anim)>>,
    pub(super) transition_opacity_motion: Option<Box<(rune_motion::Anim, rune_motion::Anim)>>,
    pub(super) enter_in_instant: bool,
    /// `El::matched` id, with the element's own (not inherited) layout spring.
    pub(super) matched: Option<(Rc<str>, Option<Spring>)>,
    pub(super) matched_motion: Option<Box<rune_motion::Anim>>,
    pub(super) above: Option<crate::el::Anchor>,
    pub(super) above_boundary: Option<String>,
    pub(crate) portal: Option<Box<crate::el::NodePortalCold>>,
    pub(super) span_y_of: Option<Rc<str>>,
    pub(super) resolved_anchor: Option<(crate::Side, crate::Align)>,
    pub(crate) scroll: Option<ScrollSpec>,
    pub(super) scroll_axes: crate::el::ScrollAxes,
    pub(super) scroll_edges: crate::el::ScrollEdges,
    /// `El::wheel_scrolls`: the viewport a wheel over this node scrolls, in place of what it
    /// starts on.
    pub(super) wheel_scrolls: Option<Box<str>>,
    /// `El::stick_bottom_stop_at`: `(target_key, top_offset)` guard that detaches `stick_bottom`
    /// before clamping to the bottom pushes `target_key` above `viewport.top + top_offset`.
    pub(super) stick_bottom_stop: Option<(Rc<str>, f32)>,
    /// Cold CSS Scroll Snap viewport and/or item spec (`El::scroll_snap_*`, `scroll_padding*`).
    pub(super) scroll_snap: Option<Box<crate::el::ScrollSnapSpec>>,
    /// `El::sticky_top`, `El::sticky_bottom` and `El::stuck_shadow`.
    pub(super) sticky: Option<Box<crate::el::Sticky>>,
    pub(super) growth: Option<Box<GrowthSpec>>,
    pub(super) glide: Option<crate::growth::FoldGlide>,
    pub(crate) a11y: crate::el::A11y,
    /// The image ratio this picture's layout took, when it sizes one side from its pixels.
    pub(super) pixel_aspect: Option<f32>,
    /// `El::aspect_fit`: the ratio and the element's own style, which the fitted size replaces.
    pub(super) aspect_fit: Option<Box<(f32, CompactStyle)>>,
    pub(super) material: Option<(crate::SystemMaterial, crate::MaterialParams)>,
    pub(crate) native_view: Option<crate::NativeView>,
    /// `El::help`.
    pub(crate) help: Option<String>,
    /// Per-keycap icons for `El::help_keys`.
    pub(crate) help_icons: Vec<(u32, crate::el::HelpKeyIcon)>,
    /// `El::help_when_truncated`.
    pub(crate) help_cut: bool,
    /// Relative descendant key path whose visible text node gates `help_cut`.
    pub(crate) help_cut_target: Option<String>,
    /// Byte offset inside `help` of trailing rows kept visible when untruncated (`0` = none).
    pub(crate) help_cut_rest: usize,
    /// `El::help_side`.
    pub(super) help_side: Option<crate::Side>,
    /// `El::help_delay`.
    pub(super) help_delay: Option<f64>,
    /// `El::help_anchor`.
    pub(super) help_anchor: Option<String>,
    /// `El::help_open`.
    pub(super) help_open: bool,
    /// `El::data`.
    pub(super) data: Vec<crate::el::data::ElData>,
    /// `El::trailing_space_on_double_click`.
    pub(in crate::runtime) trailing_space_on_double_click: Option<bool>,
    /// Public `memo` / `region` `(path, version)` identity stamped on a memo root node.
    pub(super) memo: Option<(Rc<str>, u64)>,
    #[cfg(debug_assertions)]
    pub(super) scroll_source: Option<&'static std::panic::Location<'static>>,
}

impl crate::cold::Empty for NodeCold {
    const EMPTY: &'static Self = &NodeCold {
        custom_role: None,
        elided: None,
        input: None,
        focus: crate::cold::Cold::NONE,
        static_scale: 1.0,
        time_scale: 1.0,
        trace_name: None,
        trace_namespace: None,
        ride_bottom: None,
        label: None,
        live: Vec::new(),
        run_layout: None,
        tabular_layout: None,
        live_text_seen: None,
        live_placeholder: None,
        looping: None,
        loop_times: None,
        frame_motion: None,
        opacity_motion: None,
        lead: None,
        transition: None,
        transition_motion: None,
        transition_opacity_motion: None,
        enter_in_instant: false,
        matched: None,
        matched_motion: None,
        above: None, above_boundary: None, portal: None, span_y_of: None, resolved_anchor: None,
        scroll: None,
        scroll_axes: crate::el::ScrollAxes::Y,
        scroll_edges: crate::el::ScrollEdges { fade: 0.0, fade_style: crate::el::FadeStyle::SMOOTH, margin: 0.0, anchor: false, no_anchor: false, resize_proportion: false, x_wheel: false, drag_auto_scroll: None },
        wheel_scrolls: None,
        stick_bottom_stop: None,
        scroll_snap: None,
        sticky: None,
        growth: None,
        glide: None,
        a11y: crate::el::A11y::EMPTY,
        pixel_aspect: None,
        aspect_fit: None,
        material: None,
        native_view: None,
        help: None,
        help_icons: Vec::new(),
        help_cut: false,
        help_cut_target: None,
        help_cut_rest: 0,
        help_side: None,
        help_delay: None,
        help_anchor: None,
        help_open: false,
        data: Vec::new(),
        trailing_space_on_double_click: None,
        memo: None,
        #[cfg(debug_assertions)]
        scroll_source: None,
    };
}

#[derive(Clone)]
pub(crate) struct Node {
    pub id: NodeId,
    pub path: NodePath,
    pub key: Option<Box<str>>,
    /// Boxed text spec, shaped layout and text epoch (allocated only on text nodes).
    pub(super) text_node: Option<Box<NodeText>>,
    pub(crate) handlers: crate::cold::Cold<crate::el::Handlers>,
    pub(super) cold: crate::cold::Cold<NodeCold>,
    pub vis: Visual,
    /// The hover curves of the nearest `El::hover_motion_within` at or above it (or above its
    /// anchor). Kept inline (not in `vis` or `cold`) because shells often set
    /// `hover_motion_within` on the root view, so every descendant inherits the shared `Rc`.
    pub(super) hover_within: Option<Rc<(Anim, Anim)>>,
    /// Layout target in root space: x0, y0, x1, y1 in points.
    pub target: [f32; 4],
    /// Layout target in parent space.
    pub local: MRect,
    /// Padding plus border (left, top, right, bottom): text draws inside it.
    pub(crate) inset: [f32; 4],
    /// Inherited layout spring. Kept inline because apps set custom springs on top-level panes.
    pub(super) motion: Spring,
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
    /// Inside an `El::inert` subtree (this element or an ancestor).
    pub(crate) inert: bool,
    /// Inside an `El::selection_enabled(false)` subtree no `true` reopens: its texts don't select.
    pub(crate) selection_off: bool,
    /// The direction it lays out in (`El::dir`, its own or inherited): right to left, its
    /// children's x mirror inside it and its inset's sides swap.
    pub(crate) flow: crate::el::Flow,
}

// Keep `Node` packed within three 64-byte cache lines on 64-bit since every window holds two
// ping-pong `Vec<Node>` buffers (`nodes` and `spare_nodes`).
#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Node>() == 192);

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
        self.cold.get().and_then(|c| c.portal.as_deref()).and_then(|p| p.meta.as_ref())
    }

    /// Full logical owner path when this node is a relocated [`El::portal`](crate::El::portal) root.
    #[inline]
    pub(crate) fn portal_owner_path(&self) -> Option<&str> {
        self.portal_meta().map(|m| m.owner_path.as_ref())
    }

    /// Whether one or more [`El::portal`](crate::El::portal) attachments were authored on this node.
    #[inline]
    pub(crate) fn owns_portal(&self) -> bool {
        self.cold.get().and_then(|c| c.portal.as_deref()).is_some_and(|p| p.owns_portal)
    }

    /// Whether this node participates in portal ownership, target hosting, or relocated root state.
    #[inline]
    pub(crate) fn has_portal_state(&self) -> bool {
        self.cold.get().and_then(|c| c.portal.as_deref()).is_some_and(|p| {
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
                || self.cold.get().is_some_and(|c| c.material.is_some())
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
        self.cold.get().is_some_and(|c| c.live.iter().any(|b| b.property == crate::live::Property::Rect))
    }

    #[inline]
    pub(super) fn clear_run_layout(&mut self) {
        if self.cold.get().is_some_and(|c| c.run_layout.is_some()) {
            self.cold_mut().run_layout = None;
        }
    }

    #[inline]
    pub(super) fn clear_tabular_layout(&mut self) {
        if self.cold.get().is_some_and(|c| c.tabular_layout.is_some()) {
            self.cold_mut().tabular_layout = None;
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
        if self.cold.get().is_some_and(|c| c.input.is_some()) {
            self.cold_mut().input.as_deref_mut()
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
    #[inline(always)] pub(super) const fn ime_option_as_alt(&self) -> crate::OptionAsAlt { self.flags.ime_option_as_alt() }
    #[inline(always)] pub(super) const fn ime_purpose(&self) -> crate::ImePurpose { self.flags.ime_purpose() }
    #[inline(always)] pub(super) const fn in_flow(&self) -> bool { self.flags.has(NodeFlags::IN_FLOW) }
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

    /// Zero-allocation placeholder left in `self.nodes` when a committing pass moves a
    /// `same_path` memo-reused node into the new `nodes` slice. Retains the last commit's
    /// identity, parent index, geometry and track flags that `apply` and retry restoration read.
    pub(super) fn moved_stub(old: &Self) -> Self {
        Node {
            id: old.id,
            path: NodePath::empty(),
            key: None,
            text_node: None,
            handlers: Default::default(),
            cold: Default::default(),
            vis: Visual::default(),
            hover_within: None,
            target: old.target,
            local: old.local,
            inset: old.inset,
            motion: old.motion,
            taffy: old.taffy,
            epoch: 0,
            flags: NodeFlags::moved_stub(old.flags),
            parent_idx: old.parent_idx,
            role_tag: crate::el::RoleTag::GROUP,
            vis_flags: crate::el::VisualFlags::default(),
            inert: false,
            selection_off: old.selection_off,
            flow: old.flow,
        }
    }

    /// Its hover track's curves: its own explicit `El::hover_motion`, else the inherited
    /// `El::hover_motion_within` pair, else a theme/token default (`El::token_hover_motion`).
    #[inline]
    pub(super) fn hover_motion(&self) -> Option<(Anim, Anim)> {
        if self.vis.hover_motion_default {
            self.hover_within.as_deref().or(self.vis.hover_motion.as_deref()).copied()
        } else {
            self.vis.hover_motion.as_deref().or(self.hover_within.as_deref()).copied()
        }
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
        self.cold.get().is_some_and(|c| {
            c.live.iter().any(|b| b.property == crate::live::Property::RangeValue)
        })
    }

    #[inline]
    pub(crate) fn has_help_cut_target(&self) -> bool {
        self.cold.get().is_some_and(|c| c.help_cut && c.help_cut_target.is_some())
    }

    #[inline]
    pub(crate) fn has_live_geometry(&self) -> bool {
        self.cold.get().is_some_and(|c| {
            c.live.iter().any(|b| {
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
        self.cold.get().is_some_and(|c| {
            c.aspect_fit.is_some() || c.above.as_ref().is_some_and(|a| a.fit)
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
    /// The spring `Tx::scroll_to_with` gave the running glide, on both axes; `GLIDE` when none.
    pub(super) spring: Option<rune_motion::Spring>,
    /// An app's instant scroll (`Tx::scroll_to_instant` and the like) landed less than
    /// `scroll_nudge::NUDGE_HOLD` ago, so content moved under a still pointer and hover waits
    /// for it to pass while the app steps its own glide frame by frame
    /// (`runtime/input/hover.rs`).
    pub(super) nudge: scroll_nudge::Nudge,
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
    pub glyphs: usize,
    pub shaped: u32,
}
#[cfg(test)]
#[path = "width_hold_tests.rs"]
mod width_hold_tests;
