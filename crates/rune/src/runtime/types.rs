//! Retained node, inherited paint state, scroll, growth stack and frame stats types.
use super::*;

mod tree_state;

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
}

/// What a node keeps of an element's authored tooltip after flattening: the rows and their
/// keycaps, so the tooltip, the element tree and assistive technology read the same words.
/// It reads as those words through `Deref`, and stays one pointer wide so `Option<NodeHelp>`
/// costs `NodeCold` what a boxed help did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NodeHelp(Rc<CommittedHelp>);

/// A node's help behind its pointer: the rows, and their words joined once so reading the
/// help as a string never rebuilds them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct CommittedHelp {
    rows: Vec<(String, Vec<crate::el::HelpKey>)>,
    text: String,
}

impl std::ops::Deref for NodeHelp {
    type Target = str;

    /// A node's help reads as its words: one line per row, keycaps a space after their row's.
    #[inline]
    fn deref(&self) -> &str {
        &self.0.text
    }
}

/// The words of `rows` joined: one line per row, each row's keycaps a space after it.
fn rows_text(rows: &[(String, Vec<crate::el::HelpKey>)]) -> String {
    if let [row] = rows
        && row.1.iter().all(|k| k.label.is_empty())
    {
        return row.0.clone();
    }
    let mut out = String::new();
    for (ri, row) in rows.iter().enumerate() {
        if ri > 0 { out.push('\n'); }
        out.push_str(&row.0);
        let mut wrote = !row.0.is_empty();
        for key in &row.1 {
            if key.label.is_empty() { continue; }
            if wrote { out.push(' '); }
            out.push_str(&key.label);
            wrote = true;
        }
    }
    out
}

impl NodeHelp {
    /// Built from an element's authored rows as `(words, keycaps)` pairs.
    pub(in crate::runtime) fn from_parts(rows: Vec<(String, Vec<crate::el::HelpKey>)>) -> Self {
        let text = rows_text(&rows);
        Self(Rc::new(CommittedHelp { rows, text }))
    }

    /// A link's or inline icon's help string as rows: a HELP_ROW starts a row and a
    /// HELP_KEY a keycap, the one-string encoding read once when its tooltip opens.
    pub(in crate::runtime) fn parse(text: &str) -> Self {
        let rows: Vec<(String, Vec<crate::el::HelpKey>)> = text
            .split(crate::el::HELP_ROW)
            .map(|row| {
                let mut parts = row.split(crate::el::HELP_KEY);
                let words = parts.next().unwrap_or_default().to_owned();
                let keys = parts.filter(|key| !key.is_empty()).map(|key| crate::el::HelpKey::text(key)).collect();
                (words, keys)
            })
            .collect();
        let text = rows_text(&rows);
        Self(Rc::new(CommittedHelp { rows, text }))
    }

    /// Whether two handles share the same committed help, so a tooltip that keeps drawing one
    /// can tell when its source was rebuilt.
    pub(in crate::runtime) fn shares_with(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }

    /// Its rows, first row first.
    pub(in crate::runtime) fn rows(&self) -> &[(String, Vec<crate::el::HelpKey>)] {
        &self.0.rows
    }

    /// Its words as one line per row, each row's keycaps a space after them: what the element
    /// tree, native tooltips and assistive technology read.
    pub(crate) fn words(&self) -> std::borrow::Cow<'_, str> {
        std::borrow::Cow::Borrowed(self.0.text.as_str())
    }
}

/// What packing a node's cold state takes from the commit around its element: the trace
/// namespace it inherits, whether the resolved direction mirrored it, and the picture ratio
/// and aspect its layout took.
#[derive(Clone, Default)]
pub(in crate::runtime) struct NodeColdMeta {
    pub(in crate::runtime) trace_namespace: Option<(&'static str, &'static str)>,
    pub(in crate::runtime) mirror: bool,
    pub(in crate::runtime) pixel_aspect: Option<f32>,
    pub(in crate::runtime) aspect_fit: Option<Box<(f32, CompactStyle)>>,
}

/// The fields of a node's cold state, each listed once with its empty value, what in an
/// element makes it worth keeping, and where it comes from when a node packs that state. From
/// this one table come `Empty::EMPTY`, [`NodeCold::needs`], [`NodeCold::meta_only`] and both
/// packing forms, so a field added to `NodeCold` without a line here fails to compile in every
/// generated literal instead of being silently dropped when an element is flattened.
macro_rules! node_cold_table {
    ($(
        $(#[$fmeta:meta])*
        $vis:vis $field:ident : $ty:ty = $empty:expr, need: $need:expr, from: $from:ident $(, cfg: $cfg:meta)?
    );* $(;)?) => {
        /// Rarely set per-node metadata, motion overrides, accessibility, live bindings and
        /// container specs, kept behind Cold<NodeCold> so common nodes stay under four hundred
        /// bytes.
        #[derive(Clone)]
        pub(crate) struct NodeCold {
            $( $(#[$fmeta])* $vis $field: $ty, )*
        }

        impl crate::cold::Empty for NodeCold {
            const EMPTY: &'static Self = &NodeCold {
                $( $(#[cfg($cfg)])? $field: $empty, )*
            };
        }

        impl NodeCold {
            /// Whether an element carries anything a node keeps, so its node allocates cold
            /// state at all; `meta` says this commit has trace or picture metadata for it.
            #[inline]
            pub(in crate::runtime) fn needs(el: &crate::el::ElCold, meta: bool) -> bool {
                if meta { return true; }
                $(
                    $(#[cfg($cfg)])?
                    {
                        if element_needs(el, $need) { return true; }
                    }
                )*
                false
            }

            /// A node's cold state when its only extras are the commit's metadata.
            #[inline]
            pub(in crate::runtime) fn meta_only(meta: NodeColdMeta) -> NodeCold {
                NodeCold { $( $(#[cfg($cfg)])? $field: node_cold_meta_field!($from, $field, meta, $empty), )* }
            }

            /// A node's cold state, moving what it keeps out of `el`.
            #[inline]
            pub(in crate::runtime) fn from_owned(el: crate::el::ElCold, meta: NodeColdMeta) -> NodeCold {
                NodeCold { $( $(#[cfg($cfg)])? $field: node_cold_from_field!(move, $from, $field, el, meta, $empty), )* }
            }

            /// A node's cold state, cloning what it keeps out of `el`.
            #[inline]
            pub(in crate::runtime) fn from_ref(el: &crate::el::ElCold, meta: NodeColdMeta) -> NodeCold {
                NodeCold { $( $(#[cfg($cfg)])? $field: node_cold_from_field!(clone, $from, $field, el, meta, $empty), )* }
            }
        }
    };
}

/// Runs one field's predicate over an element. The closure is an argument here rather than
/// being called where it is written, so its parameter type comes from this signature.
#[inline(always)]
fn element_needs<'a>(el: &'a crate::el::ElCold, need: impl FnOnce(&'a crate::el::ElCold) -> bool) -> bool {
    need(el)
}

/// Moves or clones one field out of an element when a node packs its cold state.
macro_rules! node_cold_take {
    (move, $el:expr, $field:ident) => { $el.$field };
    (clone, $el:expr, $field:ident) => { $el.$field.clone() };
}

/// An element's authored tooltip rows as its node keeps them.
macro_rules! node_cold_help {
    (move, $el:expr) => { $el.help.map(|h| NodeHelp::from_parts(h.into_rows())) };
    (clone, $el:expr) => {
        $el.help.as_deref().map(|h| NodeHelp::from_parts(h.rows().to_vec()))
    };
}

/// Where a node field comes from when only the commit's metadata is kept.
macro_rules! node_cold_meta_field {
    (meta, $field:ident, $meta:expr, $empty:expr) => { $meta.$field };
    ($from:ident, $field:ident, $meta:expr, $empty:expr) => { $empty };
}

/// Where a node field comes from when it packs an element's cold extras.
macro_rules! node_cold_from_field {
    ($mode:ident, copy, $field:ident, $el:expr, $meta:expr, $empty:expr) => { $el.$field };
    ($mode:ident, take, $field:ident, $el:expr, $meta:expr, $empty:expr) => { node_cold_take!($mode, $el, $field) };
    ($mode:ident, none, $field:ident, $el:expr, $meta:expr, $empty:expr) => { None };
    ($mode:ident, meta, $field:ident, $el:expr, $meta:expr, $empty:expr) => { $meta.$field };
    ($mode:ident, help, $field:ident, $el:expr, $meta:expr, $empty:expr) => { node_cold_help!($mode, $el) };
    ($mode:ident, matched, $field:ident, $el:expr, $meta:expr, $empty:expr) => {{
        let matched = node_cold_take!($mode, $el, matched);
        matched.map(|id| (id, $el.motion))
    }};
    ($mode:ident, above, $field:ident, $el:expr, $meta:expr, $empty:expr) => {{
        let mut above = node_cold_take!($mode, $el, above);
        if $meta.mirror && let Some(a) = &mut above { crate::el::mirror_anchor(a); }
        above
    }};
    ($mode:ident, help_side, $field:ident, $el:expr, $meta:expr, $empty:expr) => {
        if $meta.mirror { node_cold_take!($mode, $el, help_side).map(crate::el::mirror_side) } else { node_cold_take!($mode, $el, help_side) }
    };
}

node_cold_table! {
    pub trace_name: Option<&'static str> = None, need: |c| c.trace_name.is_some(), from: copy;
    pub trace_namespace: Option<(&'static str, &'static str)> = None, need: |_| false, from: meta;
    pub(super) ride_bottom: Option<f32> = None, need: |c| c.ride_bottom.is_some(), from: copy;
    pub label: Option<std::borrow::Cow<'static, str>> = None, need: |c| c.label.is_some(), from: take;
    pub(super) live: Vec<crate::live::Bound> = Vec::new(), need: |c| !c.live.is_empty(), from: take;
    pub(super) run_layout: Option<Rc<crate::text::RunLayout>> = None, need: |_| false, from: none;
    pub(super) tabular_layout: Option<Rc<crate::text::TabularGlyphs>> = None, need: |_| false, from: none;
    pub(super) live_text_seen: Option<u128> = None, need: |_| false, from: none;
    pub(super) live_placeholder: Option<Box<LivePlaceholder>> = None, need: |_| false, from: none;
    pub(super) looping: Option<Box<rune_motion::LoopSpec>> = None, need: |c| c.looping.is_some(), from: take;
    pub(super) loop_times: Option<u32> = None, need: |c| c.loop_times.is_some(), from: copy;
    pub(super) frame_motion: Option<Box<rune_motion::Anim>> = None, need: |c| c.frame_motion.is_some(), from: take;
    pub(super) opacity_motion: Option<Box<rune_motion::Anim>> = None, need: |c| c.opacity_motion.is_some(), from: take;
    pub(super) lead: Option<(Spring, Spring)> = None, need: |c| c.lead.is_some(), from: copy;
    pub(super) transition: Option<Box<Transition>> = None, need: |c| c.transition.is_some(), from: take;
    pub(super) transition_motion: Option<Box<(rune_motion::Anim, rune_motion::Anim)>> = None, need: |c| c.transition_motion.is_some(), from: take;
    pub(super) enter_in_instant: bool = false, need: |c| c.enter_in_instant, from: copy;
    pub(super) matched: Option<(Rc<str>, Option<Spring>)> = None, need: |c| c.matched.is_some(), from: matched;
    pub(super) matched_motion: Option<Box<rune_motion::Anim>> = None, need: |c| c.matched_motion.is_some(), from: take;
    pub(super) above: Option<crate::el::Anchor> = None, need: |c| c.above.is_some(), from: above;
    pub(super) above_boundary: Option<String> = None, need: |c| c.above_boundary.is_some(), from: take;
    pub(super) resolved_anchor: Option<(crate::Side, crate::Align)> = None, need: |_| false, from: none;
    pub(crate) scroll: Option<ScrollSpec> = None, need: |c| c.scroll.is_some(), from: copy;
    pub(super) scroll_axes: crate::el::ScrollAxes = crate::el::ScrollAxes::Y, need: |c| c.scroll_axes != crate::el::ScrollAxes::Y, from: copy;
    pub(super) scroll_edges: crate::el::ScrollEdges = crate::el::ScrollEdges { fade: 0.0, fade_style: crate::el::FadeStyle::SMOOTH, margin: 0.0, anchor: false, no_anchor: false, drag_auto_scroll: None }, need: |c| c.scroll_edges != crate::el::ScrollEdges::default(), from: copy;
    pub(super) wheel_scrolls: Option<Box<str>> = None, need: |c| c.wheel_scrolls.is_some(), from: take;
    pub(super) sticky: Option<Box<crate::el::Sticky>> = None, need: |c| c.sticky.is_some(), from: take;
    pub(super) growth: Option<Box<GrowthSpec>> = None, need: |c| c.growth.is_some(), from: take;
    pub(super) glide: Option<crate::growth::FoldGlide> = None, need: |c| c.glide.is_some(), from: copy;
    pub(crate) a11y: crate::el::A11y = crate::el::A11y::EMPTY, need: |c| c.a11y != crate::el::A11y::default(), from: take;
    pub(super) pixel_aspect: Option<f32> = None, need: |_| false, from: meta;
    pub(super) aspect_fit: Option<Box<(f32, CompactStyle)>> = None, need: |_| false, from: meta;
    pub(super) material: Option<(crate::SystemMaterial, crate::MaterialParams)> = None, need: |c| c.material.is_some(), from: copy;
    pub(crate) help: Option<NodeHelp> = None, need: |c| c.help.is_some(), from: help;
    pub(crate) help_cut: bool = false, need: |c| c.help_cut, from: copy;
    pub(super) help_side: Option<crate::Side> = None, need: |c| c.help_side.is_some(), from: help_side;
    pub(super) help_delay: Option<f64> = None, need: |c| c.help_delay.is_some(), from: copy;
    pub(super) help_anchor: Option<String> = None, need: |c| c.help_anchor.is_some(), from: take;
    pub(super) help_open: bool = false, need: |c| c.help_open, from: copy;
    pub(super) data: Vec<crate::el::data::ElData> = Vec::new(), need: |c| !c.data.is_empty(), from: take;
    #[cfg(debug_assertions)] pub(super) scroll_source: Option<&'static std::panic::Location<'static>> = None, need: |c| c.scroll_source.is_some(), from: copy, cfg: debug_assertions;
}

#[derive(Clone)]
pub(crate) struct Node {
    pub id: NodeId,
    pub path: String,
    pub key: Option<String>,
    pub role: &'static str,
    pub parent: Option<usize>,
    pub(super) taffy: SlotId,
    pub text: Option<crate::cold::SharedBox<TextSpec>>,
    pub text_layout: Option<crate::text::TextLayout>,
    /// Where `text_layout` cut the text for `El::truncate` and its kin.
    pub(crate) elided: Option<Elision>,
    pub(crate) input: Option<Box<InputSpec>>,
    pub(crate) focus: crate::cold::Cold<crate::el::FocusSpec>,
    pub(crate) handlers: crate::cold::Cold<crate::el::Handlers>,
    pub(super) cold: crate::cold::Cold<NodeCold>,
    pub vis: Visual,
    pub(crate) vis_flags: crate::el::VisualFlags,
    /// The hover curves of the nearest `El::hover_motion_within` at or above it (or above its
    /// anchor). Kept here, not in `vis`, so inheriting them doesn't copy every node's visuals.
    pub(super) hover_within: Option<Rc<(Anim, Anim)>>,
    /// Layout target in root space: x0, y0, x1, y1 in points.
    pub target: [f32; 4],
    /// Layout target in parent space.
    pub local: MRect,
    /// Padding plus border (left, top, right, bottom): text draws inside it.
    pub(crate) inset: [f32; 4],
    pub(super) motion: Spring,
    /// `El::scale`: a factor on the element's own scale, springing on `P_SCALE`.
    pub(super) static_scale: f32,
    /// `El::time_scale`: this element's own factor; the scene multiplies ancestors' in.
    pub(super) time_scale: f32,
    /// Where it sits relative to a growth row, which carries its contents' motion.
    pub(super) in_row: RowLayout,
    pub(super) width_leads: bool,
    /// Inside an `El::instant_changes` element, or one itself.
    pub(super) instant_changes: bool,
    /// `El::animated_changes` set directly on this element: stops an ancestor's `instant_changes`.
    pub(super) animated_changes: bool,
    /// Inside an `El::instant_entrances` element, or one itself: it mounts whole.
    pub(super) instant_entrances: bool,
    pub(super) streaming: bool,
    pub(super) whole: bool,
    /// Inside an `El::inert` subtree (this element or an ancestor).
    pub(crate) inert: bool,
    /// Inside an `El::selection_enabled(false)` subtree no `true` reopens: its texts don't select.
    pub(crate) selection_off: bool,
    /// The direction it lays out in (`El::dir`, its own or inherited): right to left, its
    /// children's x mirror inside it and its inset's sides swap.
    pub(crate) flow: crate::el::Flow,
    /// Whether an explicit direction governs this subtree's paragraphs.
    pub(crate) directed: bool,
    /// Where it sits in its parent (`El::unmirrored`).
    pub(crate) pin: crate::el::Pin,
    /// `P_SCALE` has a track: paint reads the sprung factor.
    pub(super) scale_track: bool,
    /// `P_GROUP_REST` fades a dropped `El::group_opacity` to full: paint reads it until it lands.
    pub(super) group_fade: bool,
    pub(super) virtual_mount: bool,
    /// Built from `El::virtualize` or `El::virtual_rows`.
    pub(super) virtual_list: bool,
    /// Built from `El::virtual_items`.
    pub(super) virtual_items: bool,
    /// `El::selection_group`.
    pub(super) selection_group: bool,
    pub(super) window_drag: crate::el::WindowDrag,
    pub(super) ime_cursor: bool,
    /// `El::ime_option_as_alt` / `El::ime_option_as_alt_mode`.
    pub(super) ime_option_as_alt: crate::OptionAsAlt,
    /// `El::ime_purpose`.
    pub(super) ime_purpose: crate::ImePurpose,
    /// Participates in its parent's normal flow (`position != Absolute && display != None`).
    pub(super) in_flow: bool,
    /// Exiting in-flow child whose main-axis slot is collapsing analytically (`hold_layout`).
    pub(super) collapsing: bool,
    /// Placeholder left in `self.nodes` after `try_reuse_memo` moves a node into the new pass.
    pub(super) moved_stub: bool,
    /// The [`crate::text::TextSystem::text_epoch`] that built `text_layout` (and `tabular_layout`).
    /// Retained layouts from an older epoch are re-shaped on relayout/reuse and repaint in `PaintKeep`.
    pub(super) text_epoch: u64,
    /// A new one each time it's built from its element; a node a region keeps keeps it
    /// (`paint_keep`).
    pub(super) epoch: u32,
}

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

    /// Zero-allocation placeholder left in `self.nodes` when a committing pass moves a
    /// `same_path` memo-reused node into the new `nodes` slice. Retains the last commit's
    /// identity, parent index, geometry and track flags that `apply` and retry restoration read.
    pub(super) fn moved_stub(old: &Self) -> Self {
        Node {
            id: old.id,
            path: String::new(),
            key: None,
            role: "group",
            parent: old.parent,
            taffy: old.taffy,
            text: None,
            text_layout: None,
            elided: None,
            input: None,
            focus: Default::default(),
            handlers: Default::default(),
            cold: Default::default(),
            vis: Visual::default(),
            vis_flags: crate::el::VisualFlags::default(),
            hover_within: None,
            target: old.target,
            local: old.local,
            inset: old.inset,
            motion: old.motion,
            static_scale: 1.0,
            time_scale: 1.0,
            in_row: RowLayout::Free,
            width_leads: false,
            instant_changes: old.instant_changes,
            animated_changes: old.animated_changes,
            instant_entrances: old.instant_entrances,
            streaming: false,
            whole: false,
            inert: false,
            selection_off: old.selection_off,
            flow: old.flow,
            directed: old.directed,
            pin: old.pin,
            scale_track: old.scale_track,
            group_fade: old.group_fade,
            virtual_mount: false,
            virtual_list: false,
            virtual_items: false,
            selection_group: false,
            window_drag: crate::el::WindowDrag::None,
            ime_cursor: false,
            ime_option_as_alt: crate::OptionAsAlt::None,
            ime_purpose: crate::ImePurpose::Normal,
            in_flow: old.in_flow,
            collapsing: false,
            moved_stub: true,
            text_epoch: 0,
            epoch: 0,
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
        self.moved_stub
    }

    /// Whether its text is a secret: marked secure, redacted, or a secure field.
    pub(crate) fn is_secure(&self) -> bool {
        self.cold.get().is_some_and(|c| c.a11y.secure)
            || self.text.as_ref().is_some_and(|t| t.redacted)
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
    pub const NAMES: [&'static str; 13] =
        ["tracks", "growth", "scroll", "reveal", "loop", "scale-settle", "video", "text-flight", "live", "virtual-fill", "text-fill", "icon-anim", "shader-clock"];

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
    /// The end a growth stack shrinks to under a reader who scrolled up (`ease_to_shrunk_end`),
    /// retargeted as its rows move.
    ShrunkEnd(f64),
}

impl GlideTo {
    /// The offset it heads for, `None` for the bottom.
    pub(super) fn offset(self) -> Option<f64> {
        match self {
            GlideTo::Bottom => None,
            GlideTo::Offset(to) | GlideTo::ShrunkEnd(to) => Some(to),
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
    Glide { v: f32, aim: f64, direct: bool },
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
    pub(super) fn shift(&self) -> f64 {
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
mod help_tests {
    use super::*;

    fn committed(el: crate::El) -> NodeCold {
        NodeCold::from_owned(el.cold.into_owned(), NodeColdMeta::default())
    }

    #[test]
    fn authored_tooltips_commit_their_rows_keys_and_icons() {
        let el = crate::el()
            .help("Toggle review")
            .help_keys([crate::HelpKey::cmd(), crate::HelpKey::shift(), crate::HelpKey::text("R")])
            .help_row("Send")
            .help_keys(["Return"]);
        let cold = committed(el);
        let help = cold.help.as_ref().expect("committed help");
        assert_eq!(help.rows().len(), 2);
        assert_eq!(help.rows()[0].0, "Toggle review");
        assert_eq!(help.rows()[0].1.iter().map(|k| k.label.as_str()).collect::<Vec<_>>(), ["⌘", "⇧", "R"]);
        assert!(help.rows()[0].1[0].icon.is_some() && help.rows()[0].1[1].icon.is_some());
        assert!(help.rows()[0].1[2].icon.is_none());
        assert_eq!(help.rows()[1].0, "Send");
        assert_eq!(help.rows()[1].1.iter().map(|k| k.label.as_str()).collect::<Vec<_>>(), ["Return"]);
        // The words read exactly as the old separator encoding's words did.
        let (key, row) = (crate::el::HELP_KEY, crate::el::HELP_ROW);
        let legacy = format!("Toggle review{key}⌘{key}⇧{key}R{row}Send{key}Return");
        assert_eq!(help.words(), crate::el::help_words(&legacy));
        assert_eq!(help.words(), "Toggle review ⌘ ⇧ R\nSend Return");
        assert_eq!(help.rows()[0].1.iter().filter(|k| k.icon.is_some()).count(), 2);
    }

    #[test]
    fn a_single_row_reads_its_words_and_keycaps_a_space_apart() {
        let cold = committed(crate::el().help("Canvas").help_keys(["Space"]));
        let help = cold.help.as_ref().expect("committed help");
        assert_eq!(help.words(), "Canvas Space");
        assert_eq!(help.rows().len(), 1);
        assert_eq!(help.rows()[0].1.len(), 1);
    }

    #[test]
    fn a_keycap_holds_separators_as_text_not_marks() {
        let cold = committed(crate::el().help("Save").help_keys([crate::HelpKey::text("\u{1f}"), crate::HelpKey::text("S")]));
        let help = cold.help.as_ref().expect("committed help");
        assert_eq!(help.rows()[0].1.iter().map(|k| k.label.as_str()).collect::<Vec<_>>(), ["S"]);
    }

    #[test]
    fn a_help_without_a_text_keeps_nothing() {
        let cold = committed(crate::el().help_keys(["Space"]));
        assert!(cold.help.is_none());
    }
}

#[cfg(test)]
#[path = "width_hold_tests.rs"]
mod width_hold_tests;
