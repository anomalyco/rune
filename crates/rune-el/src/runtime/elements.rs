use crate::Color;
pub mod inspect;
pub mod text_hit;
pub use inspect::{FlexAlign, FlexDirection, FlexInfo, FlexJustify, FlexWrap, FrameDamage, PresentedDamage};
pub use text_hit::TextHit;

/// Resolved typography of a text element ([`ElementInfo::text_style`]).
#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedTextStyle {
    /// The font family actually used after CSS family-list fallback (from the first visible
    /// shaped run, or the first available family in the stack for empty or secure text).
    pub family: Option<String>,
    pub size: f32,
    pub weight: f32,
    /// Resolved line height in points ([`TextStyle::line_px`](crate::tok::TextStyle::line_px),
    /// `1.25 * size` when auto).
    pub line_height: f32,
    pub tracking: f32,
    pub italic: bool,
}

/// A reachable inline text link from the last presented frame
/// ([`Runtime::links`](crate::Runtime::links), [`Tx::find_links`](crate::Tx::find_links)).
#[derive(Clone, Debug, PartialEq)]
pub struct ShownLink {
    /// The link identifier reported to [`El::on_link`](crate::El::on_link).
    pub id: String,
    /// One `[x, y, w, h]` box per reachable visual line the link spans, in window points,
    /// clipped to enclosing clips and the window viewport.
    pub lines: Vec<[f32; 4]>,
    /// Whether the pointer currently hovers this link.
    pub hovered: bool,
    /// Whether this link currently holds focus.
    pub focused: bool,
}

/// What tools see of one element.
#[derive(Clone, Debug)]
pub struct ElementInfo {
    pub trace_name: Option<&'static str>,
    pub trace_namespace: Option<(&'static str, &'static str)>,
    pub loop_phase: Option<f64>,
    pub focusable: bool,
    pub focused: bool,
    pub focus_visible: bool,
    pub inert: bool,
    /// Whether this element or an ancestor is disabled ([`El::disabled`](crate::El::disabled) or
    /// [`El::aria_disabled`](crate::El::aria_disabled)).
    pub disabled: bool,
    /// Playing its exit transition, or inside an element that is. Lookups by key treat it
    /// as gone; it stays listed so tools can watch the exit.
    pub exiting: bool,
    /// Airborne destination of an active [`El::matched`](crate::El::matched), [`Tx::launch`](crate::Tx::launch),
    /// or [`Tx::fly_text`](crate::Tx::fly_text) flight (or a synthetic `flight-source/<target>` entry,
    /// which retains `flying = true` while present); `false` at rest, once landed, or on destinations
    /// under Reduce Motion.
    pub flying: bool,
    pub path: String,
    pub key: Option<String>,
    /// Test selector identifier ([`El::test_id`](crate::El::test_id)).
    pub test_id: Option<String>,
    pub role: &'static str,
    pub label: Option<String>,
    /// Computed accessible name matching AccessKit (`None` for secure subtrees).
    pub accessible_name: Option<String>,
    /// What a text element shows (none for a secure field). An element of role `"text"` drawn
    /// from several texts, such as rune-kit's `RollingText`, gives its label.
    pub text: Option<String>,
    pub rect: [f32; 4],
    pub target: [f32; 4],
    /// Effective opacity from [`El::opacity`], [`El::live_opacity`], [`El::group_opacity`],
    /// presence transitions and fade loops, ancestors included. Does not include
    /// [`El::layer_opacity`] (see [`Self::layer_opacity`]).
    pub opacity: f32,
    /// Effective static layer opacity ([`El::layer_opacity`]), this element's value multiplied
    /// by its ancestors'. Static paint-only fade; `1.0` when unfaded.
    pub layer_opacity: f32,
    /// Effective uniform scale, including ancestors and the presence transition.
    pub scale: f32,
    /// Additive blur culling margin in logical points, including scaled ancestor sigmas.
    /// Three times this value bounds filter support; it is not the equivalent Gaussian sigma.
    pub blur: f32,
    /// Presented backdrop blur standard deviation in logical points ([`El::backdrop_blur`]);
    /// `0.0` when unset or disabled by [`Cx::system_reduced_transparency`](crate::Cx::system_reduced_transparency).
    pub backdrop_blur: f32,
    pub radius: f32,
    pub fill: Color,
    /// Effective resolved surface fill including `El::system_material` fallback,
    /// `group_fill` / `hover_fill` / `press_fill`, and composited `focus_highlight` /
    /// `focus_fill` / `hover` / `press` overlays (prior to element opacity). `None` when
    /// no visible surface fill resolves.
    pub effective_fill: Option<Color>,
    /// Presented border colour, when this element has a non-zero border width.
    pub border_color: Option<Color>,
    pub text_color: Option<Color>,
    /// Resolved typography for text, rich text and text input elements.
    pub text_style: Option<ResolvedTextStyle>,
    /// Padding plus border `[left, top, right, bottom]` in window points: text draws inside it.
    pub inset: [f32; 4],
    /// Authored margin `[left, top, right, bottom]` resolved to window points (`[0.0; 4]` on
    /// exiting or synthetic entries). Matches [`Self::inset`]'s edge order, with horizontal edges
    /// swapped for flowing children inside an RTL parent.
    pub margin: [f32; 4],
    /// Authored flex layout properties for live `Display::Flex` elements; `None` for grid, block,
    /// hidden, exiting, and synthetic entries.
    pub layout: Option<FlexInfo>,
    /// Innermost enclosing [`memo`](crate::memo) or [`region`](crate::region) full nested path
    /// (e.g. `"outer/inner"`) and env-mixed version hash. Internal `cached()` wrappers are omitted;
    /// `None` outside any memo/region or on synthetic entries.
    pub memo: Option<(String, u64)>,
    /// Laid-out text `[width, height]` in window points (`None` for non-text elements and secure text).
    pub text_size: Option<[f32; 2]>,
    /// Whether this text element wraps lines ([`El::wrap`]).
    pub wrap: bool,
    /// Whether this text element truncates or line-clamps on purpose
    /// ([`El::truncate`], [`El::truncate_fade`], or [`El::max_lines`]).
    pub truncate: bool,
    /// Whether truncation or line clamping cut or faded the text on the last frame
    /// (`false` for secure text).
    pub text_cut: bool,
    /// Whether this element clips its descendants (a scroll viewport,
    /// [`El::clip_soft`]/[`El::clip_rounded`]/[`El::clip_corners`]/[`El::clip_fade`], or an active scene mask).
    pub clips: bool,
    /// Axes this element scrolls along (`[x, y]`).
    pub scroll_axes: [bool; 2],
    /// Whether this element paints above siblings ([`El::raise`]).
    pub raised: bool,
    pub hover: f32,
    pub press: f32,
    pub moving: bool,
    pub parent: Option<usize>,
    /// The part of `rect` its ancestors' clips leave visible.
    pub visible: [f32; 4],
    /// Words of this text are still fading in.
    pub revealing: bool,
    /// Inside a growth row whose height is moving: its visible part is being revealed.
    pub in_growing_row: bool,
    /// This node is riding a scroll: a wheel or trackpad, its momentum, or a glide
    /// (`Tx::scroll_to`, `scroll_to_with`, `scroll_to_bottom`).
    pub scrolling: bool,
    /// How far its scroll viewports' offsets carry it this frame, x and y in the window's points
    /// (scaled and turned as `rect` is): `rect` sits this much left and up of where it would
    /// unscrolled. Motion checks add it back, so they judge an element against the content it
    /// scrolls with.
    pub scrolled: [f32; 2],
    /// Invisible estimated extent of a virtual list, not a drawable surface.
    pub virtual_extent: bool,
    /// Property-specific intentional cuts for 1:1 live bindings (never smoothed bindings).
    pub live_intent: u32,
    /// On the focused text field: its caret line in window points (see [`Cx::caret`]).
    pub caret: Option<[f32; 4]>,
    /// On the focused text field (or a menu-held non-empty selection), unless secure: its
    /// selection's anchor and focus, UTF-8 bytes of its text (equal for a caret).
    pub edit_range: Option<[usize; 2]>,
    /// On the focused text field, unless secure: active IME composition byte range `[start, end]`
    /// inside the field's display text (`None` when not composing).
    pub preedit_range: Option<[usize; 2]>,
    /// Horizontal scroll offset in logical points of a focused or menu-held single-line text field
    /// (`0.0` when un-scrolled, blurred outside a field menu, secure, or not single-line).
    pub single_line_scroll: f32,
    /// Dragging it starts an OS drag ([`El::drag_out`]).
    pub drag_out: bool,
    /// Its tooltip and accessibility help ([`El::help`]).
    pub help: Option<String>,
    /// Its explicit accessibility description ([`El::description`], [`El::description_static`]),
    /// omitting empty strings. Separate from [`Self::help`].
    pub description: Option<String>,
    /// The part of this [`El::selectable`] text that is selected, as copying would take it.
    pub selected: Option<String>,
    /// Its outline depth ([`El::level`]).
    pub level: Option<u32>,
    /// Whether it is open ([`El::expanded`]); `None` when it can't open.
    pub expanded: Option<bool>,
    /// A selected item of a list, tree, table or group ([`El::focus_selected`]).
    pub item_selected: bool,
    /// Whether the element is still changing ([`El::busy`], ARIA `aria-busy`).
    pub busy: bool,
    /// How far [`El::sticky_top`], [`El::sticky_bottom`], [`El::sticky_left`] or
    /// [`El::sticky_right`] moved it from where scrolling put it this frame, in points: vertical
    /// shift when non-zero, otherwise horizontal shift (for backward compatibility; see
    /// `stuck_xy` for simultaneous two-axis sticky shifts). `rect` already includes it.
    pub stuck: f32,
    /// Per-axis sticky shift `[dx, dy]` this frame, in points: positive `dx` shifts right
    /// (`sticky_left` in LTR or `sticky_right` mirrored in RTL), negative `dx` shifts left
    /// (`sticky_right` in LTR or `sticky_left` mirrored in RTL), positive `dy` shifts down
    /// (`sticky_top`), negative `dy` shifts up (`sticky_bottom`). `[0.0, 0.0]` when not stuck.
    /// `rect` already includes it.
    pub stuck_xy: [f32; 2],
    /// True when this visible [`El::system_material`](crate::El::system_material) element fell
    /// back to its solid fallback fill on the last frame — either because it exceeded the window's
    /// native material cap ([`App::max_native_materials`](crate::App::max_native_materials),
    /// default [`MAX_NATIVE_MATERIALS`](crate::MAX_NATIVE_MATERIALS)) or during
    /// [`Runtime::frame_snapshot`](crate::Runtime::frame_snapshot).
    pub material_fallback: bool,
}
/// Privacy-safe, copyable wireframe snapshot of one presented element visited by
/// `Runtime::visit_layout`.
///
/// Enforces the static-label privacy boundary at the type level: exposes only compile-time
/// `&'static str` identifiers ([`Self::role`] and [`Self::trace_name`]) and never dynamic text,
/// labels, keys, test IDs, accessible names, tooltips, or user input content.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct LayoutNode {
    /// Stable internal node identifier (matching Rune's retained `NodeId(u64)`).
    pub id: u64,
    /// Nearest presented ancestor's stable identifier, or `None` for the root.
    pub parent_id: Option<u64>,
    /// Presented bounding box `[x, y, w, h]` in logical window points.
    pub rect: [f32; 4],
    /// Portion of [`Self::rect`] left visible after applying ancestor clips `[x, y, w, h]`.
    pub visible: [f32; 4],
    /// Static element role name (same as [`ElementInfo::role`]).
    pub role: &'static str,
    /// Optional compile-time [`El::trace_name`](crate::El::trace_name) label.
    pub trace_name: Option<&'static str>,
    /// Effective resolved surface fill prior to element opacity (same as [`ElementInfo::effective_fill`]).
    pub effective_fill: Option<Color>,
    /// Presented border colour when border width is non-zero (same as [`ElementInfo::border_color`]).
    pub border_color: Option<Color>,
    /// Primary corner radius in logical points (same as [`ElementInfo::radius`]).
    pub radius: f32,
    /// Effective opacity including ancestors (same as [`ElementInfo::opacity`]).
    pub opacity: f32,
    /// Whether this element clips its descendants (same as [`ElementInfo::clips`]).
    pub clips: bool,
    /// Axes this element scrolls along (`[x, y]`).
    pub scroll_axes: [bool; 2],
    /// This scroll container's own drawn scroll offset `[x, y]` in content points (`[0.0, 0.0]` when not scrollable).
    pub scroll_offset: [f32; 2],
    /// Cumulative scroll offset carried from enclosing scroll viewports in window points (same as [`ElementInfo::scrolled`]).
    pub scrolled: [f32; 2],
    /// Whether this element is a secure input/container or lies inside a secure ancestor.
    pub is_secure: bool,
    /// Whether this element or an ancestor is disabled.
    pub disabled: bool,
    /// Whether this element currently holds keyboard focus.
    pub focused: bool,
    /// Whether the pointer currently hovers this element.
    pub hovered: bool,
    /// Whether a pointer press is currently active on this element.
    pub pressed: bool,
}

impl LayoutNode {
    /// Internal constructor used by `rune-runtime` to build a `#[non_exhaustive]` `LayoutNode`.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    #[doc(hidden)] pub const fn new(
        id: u64,
        parent_id: Option<u64>,
        rect: [f32; 4],
        visible: [f32; 4],
        role: &'static str,
        trace_name: Option<&'static str>,
        effective_fill: Option<Color>,
        border_color: Option<Color>,
        radius: f32,
        opacity: f32,
        clips: bool,
        scroll_axes: [bool; 2],
        scroll_offset: [f32; 2],
        scrolled: [f32; 2],
        is_secure: bool,
        disabled: bool,
        focused: bool,
        hovered: bool,
        pressed: bool,
    ) -> Self {
        Self {
            id,
            parent_id,
            rect,
            visible,
            role,
            trace_name,
            effective_fill,
            border_color,
            radius,
            opacity,
            clips,
            scroll_axes,
            scroll_offset,
            scrolled,
            is_secure,
            disabled,
            focused,
            hovered,
            pressed,
        }
    }
}
