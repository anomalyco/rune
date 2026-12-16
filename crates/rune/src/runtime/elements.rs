//! Element inspection (`Runtime::elements`, `presented`, `presented_pose`, `find`,
//! `text_offset_at`). Point picking lives in `runtime/pick.rs`.
use super::*;

pub(crate) mod inspect;
mod occluders;
mod overflow;
mod queries;
mod role_query;
mod text_hit;
pub use inspect::{FlexAlign, FlexInfo, FlexJustify, FrameDamage, PresentedDamage};
pub use text_hit::TextHit;
pub(in crate::runtime) use inspect::LastDamage;
pub(in crate::runtime) use occluders::tooltip_occluder;
pub use occluders::Occluder;
pub use overflow::{OverflowKind, OverflowWarning};
pub use queries::ClickError;
pub use role_query::RoleQueryError;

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

/// One `El::matched` handover completed on the last frame: `from` left the tree at `from_rect`
/// as `to` took over on the same frame at `to_rect`.
#[derive(Clone, Debug, PartialEq)]
pub struct MatchedHandover {
    /// Element tree path of the leaving source (`ElementInfo::path`).
    pub from: String,
    /// Element tree path of the arriving target (`ElementInfo::path`).
    pub to: String,
    /// Drawn rect `[x, y, w, h]` of `from` on its last frame, in window points.
    pub from_rect: [f32; 4],
    /// Drawn rect `[x, y, w, h]` of `to` on the handover frame, in window points.
    pub to_rect: [f32; 4],
}

/// What an element presents beyond its rect and opacity, as of the last frame
/// ([`Runtime::presented_pose`]).
#[derive(Clone, Debug, PartialEq)]
pub struct Pose {
    rotation: f32,
    rotate_y: f32,
    rotate_x: f32,
    scale: f32,
    shadows: Vec<crate::el::Shadow>,
    moving: bool,
}

impl Pose {
    /// Own presented `El::rotate`, in radians clockwise (excluding ancestors).
    pub fn rotation(&self) -> f32 { self.rotation }
    /// Own presented `El::rotate_y` / `El::live_rotate_y`, in radians about Y (excluding ancestors).
    pub fn rotate_y(&self) -> f32 { self.rotate_y }
    /// Own presented `El::rotate_x` / `El::live_rotate_x`, in radians about X (excluding ancestors).
    pub fn rotate_x(&self) -> f32 { self.rotate_x }
    /// Effective uniform scale, ancestors included (as [`ElementInfo::scale`]).
    pub fn scale(&self) -> f32 { self.scale }
    /// The element's presented shadows: `El::box_shadow` at their current sprung geometry and
    /// colour, followed by any active [`El::stuck_shadow`]s scaled by their current sticky fade.
    pub fn shadows(&self) -> &[crate::el::Shadow] { &self.shadows }
    /// A spring or decorative loop still moves its rect, scale, rotation, icon turn or shadows,
    /// or an ancestor's. An active repeating loop does not settle.
    pub fn moving(&self) -> bool { self.moving }
}

impl RuntimeCore {
    /// Tracks the last tick sampled, by element path and property name: what spent this
    /// frame animating. Tracks of nodes no longer in the tree report their node id.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))] pub(crate) fn touched_tracks(&self) -> Vec<(String, &'static str, bool)> {
        let store = self.scene.store();
        let mut out: Vec<_> = store.touched_tracks().map(|(track, node, p)| {
            let path = self.tree.node_by_id(node).map_or_else(|| format!("node:{}", node.0), |n| n.path.to_string());
            (path, prop_name(p.0), store.is_active(track))
        }).collect();
        // A growth row's feathered edge (`GrowTrack::mask`) paints as it eases out, after its height
        // has landed: it is a track of its own here.
        out.extend(self.motion.grows.iter().filter(|(_, g)| g.mask > 0.01).filter_map(|(&id, _)| {
            self.tree.node_by_id(id).map(|n| (n.path.to_string(), "mask", true))
        }));
        out.sort();
        out.dedup();
        out
    }

    /// What a move of `v` points inside node `i` (a scroll viewport's offset) comes to in the
    /// window: scaled and turned as its children draw.
    pub(crate) fn content_to_window(&self, i: usize, v: [f32; 2]) -> [f32; 2] {
        let Some(h) = self.paint.inh_scratch.get(i) else { return v };
        let m = self.paint.inh_mod_of(h);
        let [x, y] = v.map(|c| c * m.scale);
        match m.turn.checked_sub(1).and_then(|k| self.paint.turn_scratch.get(k as usize)) {
            Some(t) => {
                let [wx, wy] = t.map_vector_f64([f64::from(x), f64::from(y)]);
                [wx as f32, wy as f32]
            }
            None => [x, y],
        }
    }

    /// Wide `f64` counterpart to [`Self::content_to_window`] preserving sub-point scroll shifts
    /// past `2^24` points for accessibility transforms and bounds.
    pub(crate) fn content_to_window_f64(&self, i: usize, v: [f64; 2]) -> [f64; 2] {
        let Some(h) = self.paint.inh_scratch.get(i) else { return v };
        let m = self.paint.inh_mod_of(h);
        let k = f64::from(m.scale);
        let [x, y] = [v[0] * k, v[1] * k];
        match m.turn.checked_sub(1).and_then(|t_idx| self.paint.turn_scratch.get(t_idx as usize)) {
            Some(t) => t.map_vector_f64([x, y]),
            None => [x, y],
        }
    }

    /// `El::matched` handovers completed on the last frame, with both drawn rects in window points.
    pub fn matched_handovers(&self) -> Vec<MatchedHandover> {
        self.motion.handovers().iter().map(|h| {
            let to_rect = self.tree.node_index.get(&h.to_id)
                .and_then(|&i| self.paint.drawn.get(i).copied())
                .unwrap_or(h.start_rect);
            MatchedHandover {
                from: h.from_path.clone(),
                to: h.to_path.clone(),
                from_rect: h.from_rect,
                to_rect,
            }
        }).collect()
    }

    /// Per-viewport vertical scroll snapshots for `motion_gate` recording.
    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), test))]
    #[inline]
    pub(crate) fn scroll_samples(&self) -> Vec<crate::motion_gate::check::ScrollSample> {
        self.rich_scroll_samples()
    }

    pub fn elements(&self) -> Vec<ElementInfo> {
        #[cfg(test)]
        ELEMENTS_BUILDS.with(|c| c.set(c.get() + 1));
        fn intent(n: &Node) -> u32 {
            n.live.iter().filter(|b| b.enter.is_none()).fold(0, |bits, b| bits | match b.property {
                crate::live::Property::Offset => 1,
                crate::live::Property::Scale | crate::live::Property::Rotation | crate::live::Property::RotateY | crate::live::Property::RotateX | crate::live::Property::Rect | crate::live::Property::WidthFrac | crate::live::Property::HeightFrac | crate::live::Property::Width | crate::live::Property::Height => 1 | 2,
                crate::live::Property::Opacity => 4,
                _ => 0,
            })
        }
        let store = self.scene.store();
        let animating = |id: NodeId| store.is_animating(id, prop::FRAME) || store.is_animating(id, prop::TRAVEL)
            || store.is_animating(id, prop::PRESENCE) || store.is_animating(id, prop::PRESENCE_OPACITY) || store.is_animating(id, prop::OFFSET) || store.is_animating(id, prop::SCALE) || store.is_animating(id, P_PRESS_SCALE) || store.is_animating(id, P_PRESS_SCALE_Y) || store.is_animating(id, P_HOVER_SCALE) || store.is_animating(id, P_GROUP_SCALE) || store.is_animating(id, P_PRESS_OX) || store.is_animating(id, P_PRESS_OY)
            || store.is_animating(id, P_SCALE) || store.is_animating(id, P_W_FRAC) || store.is_animating(id, P_H_FRAC) || store.is_animating(id, P_LIVE_W) || store.is_animating(id, P_LIVE_H) || store.is_animating(id, prop::ROTATION) || store.is_animating(id, P_ROTATE_Y) || store.is_animating(id, P_ROTATE_X) || paint_pose_springing(store, id)
            || self.motion.loop_runs(id, store.node_time(id), self.reduced_motion);
        let sel_ranges = self.selection_ranges();
        let menu_held = self.menu_held_input();
        let (sem_view, rels) = (self.semantic_view(), crate::a11y::key_index::Relations::lazy());
        let mut elements: Vec<_> = self.tree.nodes
            .iter()
            .enumerate()
            .filter_map(|(i, n)| {
                let p = self.scene.presented(n.id)?;
                let exiting = self.subtree_exiting(i);
                let flight = self.motion.flights().iter().find(|f| f.lands(&n.path, n.key.as_deref()));
                let mut moving = flight.is_some() || animating(n.id) || self.motion.grows.get(&n.id).is_some_and(|g| g.moving());
                let drawn = self.offset_xywh_for_presented(i, self.paint.drawn.get(i).copied().unwrap_or_else(|| [p.rect.x, p.rect.y + self.root_y_offset(), p.rect.w, p.rect.h]));
                // A flight carries the destination's laid-out text, which can be narrower than
                // its box. Report the box carried along with it, so the element lands on its own
                // frame instead of jumping out to it when the flight ends.
                let rect = flight.map_or(drawn, |f| {
                    let (d, c) = (f.destination, f.presented);
                    let (zx, zy) = (c.w / d.w.max(1e-3), c.h / d.h.max(1e-3));
                    [c.x + (drawn[0] - d.x) * zx, c.y + (drawn[1] - d.y) * zy, drawn[2] * zx, drawn[3] * zy]
                });
                let s = self.env.scale;
                let clip = match flight {
                    Some(f) if !self.motion.launches().flying(n.id) => f.clip.map(|v| v * s),
                    _ => self.presented_node_clip_px(i, rect[1]),
                };
                let (x0, y0) = (rect[0].max(clip[0] / s), rect[1].max(clip[1] / s));
                let (x1, y1) = ((rect[0] + rect[2]).min(clip[2] / s), (rect[1] + rect[3]).min(clip[3] / s));
                let visible = [x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0)];
                let revealing = flight.is_some() || self.motion.reveal_fading(n.id);
                let mut disabled = n.a11y.disabled || n.focus.disabled;
                let mut in_growing_row = false;
                let mut scrolling = false;
                let mut scrolled = [0.0; 2];
                let mut live_intent = intent(n);
                // Held at its landing width this frame: its re-layout is the design.
                if self.motion.holds_landing(n.id) {
                    live_intent |= 1 | 2;
                }
                // A group_opacity swap under an instant hover group is a deliberate cut (Beta's
                // status/close swap), for it and what it contains: opacity and transition intent.
                let up = |from: Option<usize>| std::iter::successors(from, |&pi| self.tree.nodes[pi].parent());
                if let Some(gi) = up(Some(i)).find(|&j| self.tree.nodes[j].vis.group_opacity.is_some()) {
                    let group = up(self.tree.nodes[gi].parent())
                        .map(|pi| &self.tree.nodes[pi])
                        .find(|g| g.vis.tracks_hover_paint() || g.vis_flags.hover_group());
                    if group.and_then(|g| g.hover_motion(&self.tree.tables)).is_some_and(|(e, x)| [e, x].iter().any(|a| matches!(a.curve, rune_motion::Curve::Instant))) {
                        live_intent |= 4 | 16;
                    }
                }
                // Offsets are in points inside the scroll viewport; `rect` is in the window, after
                // every scale and turn above. Below a lift (a flight or launch drawn over the
                // window), the scales holding still above it carry them, unturned.
                let mut lifted: Option<(f32, u32)> = None;
                let mut j = i;
                let mut steps = 0usize;
                loop {
                    let to_window = |at: Option<usize>, v: [f32; 2]| match lifted {
                        Some((k, turn)) => {
                            let [x, y] = v.map(|c| c * k);
                            match turn.checked_sub(1).and_then(|t| self.paint.turn_scratch.get(t as usize)) {
                                Some(t) => {
                                    let [wx, wy] = t.map_vector_f64([f64::from(x), f64::from(y)]);
                                    [wx as f32, wy as f32]
                                }
                                None => [x, y],
                            }
                        }
                        None => at.map_or(v, |at| self.content_to_window(at, v)),
                    };
                    if j != i && let Some(st) = self.scroll.scrolls.get(&self.tree.nodes[j].id) {
                        let [x, y] = to_window(Some(j), [st.drawn_x, st.drawn.y() as f32]);
                        scrolled = [scrolled[0] + x, scrolled[1] + y];
                    }
                    // A launch, and what it carries, leaves under the offsets it launched against
                    // and takes on the scroll's only as it lands.
                    let id = self.tree.nodes[j].id;
                    let parent = self.tree.nodes[j].parent();
                    let fix = self.motion.launches().carried(&self.scene, id);
                    if fix != [0.0; 2] {
                        let k = parent.and_then(|p| self.paint.inh_scratch.get(p)).map_or(1.0, |h| self.paint.inh_cold_of(h).still.0);
                        scrolled = [scrolled[0] - fix[0] * k, scrolled[1] - fix[1] * k];
                    }
                    if lifted.is_none() && self.motion.flying.iter().any(|f| f.0 == id) {
                        let is_launch = self.motion.launches().launched(id);
                        let in_place = self.tree.nodes[j].vis.flight_in_place && !is_launch;
                        lifted = Some(parent.and_then(|p| self.paint.inh_scratch.get(p)).map_or((1.0, 0), |h| {
                            let c = self.paint.inh_cold_of(h);
                            (if is_launch { c.still.0 } else { c.held.0 }, if in_place { self.paint.inh_mod_of(h).turn } else { 0 })
                        }));
                    }
                    steps += 1;
                    if steps >= self.tree.nodes.len() { break; }
                    let Some(pi) = step_up(&self.tree.nodes, j) else { break };
                    let p = &self.tree.nodes[pi];
                    disabled |= p.a11y.disabled || p.focus.disabled;
                    moving |= animating(p.id)
                        || self.motion.stacks.get(&p.id).is_some_and(|s| s.moving)
                        || self.scroll.scrolls.get(&p.id).is_some_and(|s| s.slack.moving() || s.glide().is_some());
                    live_intent |= intent(p);
                    scrolling |= self.scroll.scrolls.get(&p.id).is_some_and(ScrollState::moving);
                    in_growing_row |= self.motion.grows.get(&p.id).is_some_and(|g| g.moving());
                    j = pi;
                }
                let secure = self.tree.node_is_secure(i);
                let text_size = (!secure).then(|| {
                    let spec = n.text_spec()?;
                    if let (Some(r), Some((_, at))) = (&n.run_layout, &spec.cold.advance_in)
                        && let Some(w) = r.advance(*at, s)
                    {
                        return Some([w, crate::text::spec_height(&r.layout, spec.style, s, spec.exact_lines) / s]);
                    }
                    if let Some(glide) = self.motion.wrap_glides.get(&n.id) {
                        return Some(glide.size());
                    }
                    let laid = n.text_layout()?;
                    let l = laid.view();
                    // Parley shapes an empty string as a synthetic space to hold line metrics;
                    // without inline boxes, an empty text node has zero laid-out width.
                    let w = if spec.display_str(n.input.as_deref()).is_empty() && spec.cold.inline_boxes.is_empty() {
                        0.0
                    } else {
                        text_width(if spec.wrap { l.width() } else { l.full_width() }) / s
                    };
                    let h = l.spec_height_with_mode(spec.style, s, spec.exact_lines, spec.cold.line_height_mode) / s;
                    Some([w, h])
                }).flatten();
                let layout_info = if !exiting
                    && i < self.commit.memo.present_len
                    && self.commit.layout.mounted_node_index(n.id.0).is_some()
                {
                    let parent_node = n.parent().and_then(|pi| self.tree.nodes.get(pi));
                    inspect::margin_and_flex(self.commit.layout.style(n.taffy), n, parent_node, &self.tree.tables, self.viewport.0)
                } else {
                    ([0.0; 4], None)
                };
                Some(ElementInfo {
                    trace_name: n.trace_name,
                    trace_namespace: n.trace_namespace,
                    loop_phase: self.motion.loop_track(n.id).map(|l| {
                        if l.held(self.reduced_motion) && !l.is_finite() { 0.0 }
                        else { l.phase(self.scene.store().node_time(n.id)) }
                    }),
                    focusable: self.can_focus(i),
                    focused: self.kbd.focus.path() == Some(&n.path),
                    focus_visible: self.kbd.focus.keyboard() && self.kbd.focus.path() == Some(&n.path),
                    inert: !self.allowed(i) || exiting,
                    disabled,
                    exiting,
                    flying: self.motion.launches().flying(n.id),
                    path: n.path.to_string(),
                    key: n.key.as_deref().map(str::to_owned),
                    test_id: n.a11y.more.as_deref().and_then(|m| m.test_id.as_deref()).filter(|s| !s.is_empty()).map(str::to_owned),
                    role: n.role(),
                    label: (!secure).then(|| n.label.as_deref().map(str::to_owned)).flatten(),
                    accessible_name: crate::a11y::node::accessible_name(sem_view, i, &rels),
                    text: match &n.text() {
                        Some(t) => (!secure).then(|| t.source_text_for(n.input.as_deref()).to_owned()),
                        // A text built from several (a rolling label's glyphs) reads as its label.
                        None => (!secure).then(|| n.label.as_deref().map(str::to_owned)).flatten().filter(|_| n.role() == "text"),
                    },
                    rect,
                    target: [n.target[0], n.target[1], n.target[2] - n.target[0], n.target[3] - n.target[1]],
                    opacity: flight.map_or_else(|| self.paint.inh_scratch.get(i).map_or(p.opacity, |h| h.opacity), |f| f.target_alpha),
                    layer_opacity: if flight.is_some() { 1.0 } else { self.tree.effective_layer_opacity(i) },
                    scale: if flight.is_some() { 1.0 } else { self.effective_element_scale(i, p.transform.scale.x) },
                    blur: if flight.is_some() { 0.0 } else { self.paint.inh_scratch.get(i).map_or(p.blur, |h| self.paint.inh_cold_of(h).blur) },
                    backdrop_blur: if flight.is_some() || self.host.system_reduced_transparency { 0.0 } else { n.vis.backdrop_blur },
                    radius: p.radius.0[0],
                    fill: self.color(n.id, P_FILL, n.vis.fill),
                    effective_fill: self.effective_surface_fill(i),
                    border_color: (n.vis.border_width() > 0.0).then(|| self.color(n.id, P_BORDER, n.vis.border())),
                    text_color: paint_tracks::text_color(n)
                        .map(|c| paint_tracks::group_tint(n, self.color(n.id, P_TEXT, c), group_lit(&self.scene, n, self.paint.inh_scratch.get(i).map_or(0.0, |h| self.paint.inh_mod_of(h).group)))),
                    text_style: n.text_spec().map(|spec| {
                        let family = if secure {
                            self.text.resolved_family(spec.style.family)
                        } else {
                            n.text_layout()
                                .and_then(crate::text::resolved_family_of)
                                .or_else(|| self.text.resolved_family(spec.style.family))
                        };
                        ResolvedTextStyle {
                            family,
                            size: spec.style.size,
                            weight: spec.style.weight,
                            line_height: spec.style.line_px(),
                            tracking: spec.style.tracking,
                            italic: spec.style.italic,
                        }
                    }),
                    inset: self.tree.tables.node_inset(n),
                    margin: layout_info.0,
                    layout: layout_info.1,
                    memo: inspect::innermost_memo(&self.tree.nodes, i),
                    text_size,
                    wrap: n.text().is_some_and(|t| t.wrap),
                    truncate: n.text().is_some_and(|t| t.truncate || t.truncate_fade || t.max_lines > 0),
                    text_cut: !secure && n.text_cut(&self.tree.tables, s),
                    clips: n.scroll.is_some() || n.vis.clip.is_some() || n.vis.clip_radius.is_some() || !p.mask.is_none(),
                    scroll_axes: [n.scroll.is_some() && n.scroll_axes.x(), n.scroll.is_some() && n.scroll_axes.y()],
                    raised: n.vis_flags.raise(),
                    hover: if (n.focus.highlight.is_some() && self.highlight_visible(i)) || (n.focus.fill.is_some() && self.focus_ring_visible(i)) { 1.0 }
                        else { self.scene.get(n.id, P_HOVER).unwrap_or(0.0) },
                    press: self.scene.get(n.id, P_PRESS).unwrap_or(0.0),
                    moving,
                    parent: n.parent(),
                    visible,
                    revealing,
                    in_growing_row,
                    scrolling,
                    scrolled,
                    live_intent,
                    caret: self.caret_rect(&self.tree.nodes, i),
                    edit_range: n.input.as_ref().filter(|inp| !secure && !inp.edit.is_secure() && (inp.edit.focused || (menu_held == Some(i) && inp.edit.anchor != inp.edit.focus))).map(|inp| [inp.edit.anchor, inp.edit.focus]),
                    preedit_range: n.input.as_ref().filter(|inp| !secure && inp.edit.focused && !inp.edit.is_secure()).and_then(|inp| {
                        let (p, _) = inp.edit.preedit()?;
                        let start = inp.edit.display_preedit_start();
                        Some([start, start + p.len()])
                    }),
                    single_line_scroll: n.input.as_ref().filter(|inp| !secure && inp.single_line && !inp.edit.is_secure() && (inp.edit.focused || menu_held == Some(i))).map_or(0.0, |_| self.edit.single_line_scroll(&n.path)),
                    drag_out: n.handlers.drag_out.is_some(),
                    help: (!secure).then(|| self.node_help_text(i).map(|h| crate::el::help_words(h).into_owned())).flatten(),
                    description: (!secure).then(|| n.a11y.more.as_deref().and_then(|m| m.description.as_deref()).filter(|d| !d.is_empty()).map(str::to_owned)).flatten(),
                    selected: n.text().filter(|t| t.selectable && !secure).and_then(|t| {
                        let (a, b) = selectable::range_in(&sel_ranges, i)?;
                        t.copy_slice(a as u32, b as u32)
                    }),
                    level: n.a11y.level,
                    expanded: n.a11y.expanded,
                    item_selected: n.focus.selected,
                    busy: n.a11y.more.as_deref().is_some_and(|m| m.busy()),
                    stuck: sticky::scalar_stuck(self.scroll.stuck.get(i).copied().unwrap_or([0.0; 2])),
                    stuck_xy: self.scroll.stuck.get(i).copied().unwrap_or([0.0; 2]),
                    material_fallback: self.paint.material_fallback(n.id),
                    virtual_extent: self.commit.virtuals.contains_key(n.path.as_str()) && n.vis.fill.a == 0.0
                        && n.vis.border_width() == 0.0 && n.vis.shadows.is_empty() && n.text().is_none() && n.vis.icon.is_none(),
                })
            })
            .collect();
        for f in self.motion.flights() {
            let r = if self.reduced_motion { f.source } else { f.presented };
            let c = if self.reduced_motion { f.source_clip } else { f.clip };
            let path = format!("flight-source/{}", f.target_key);
            let t = f.destination;
            elements.push(ElementInfo {
                trace_name: None,
                trace_namespace: None,
                loop_phase: None,
                focusable: false, focused: false, focus_visible: false, inert: true, disabled: false, exiting: false, flying: true,
                key: Some(path.clone()), test_id: None, path, role: "text", label: None, accessible_name: None, text: None,
                rect: [r.x, r.y, r.w, r.h], target: [t.x, t.y, t.w, t.h],
                opacity: f.source_alpha, layer_opacity: 1.0, scale: 1.0, blur: 0.0, backdrop_blur: 0.0, radius: 0.0, fill: Color::TRANSPARENT, effective_fill: None, border_color: None, text_color: None, text_style: None,
                inset: [0.0; 4], margin: [0.0; 4], layout: None, memo: None, text_size: None, wrap: false, truncate: false, text_cut: false, clips: false, scroll_axes: [false, false], raised: false,
                hover: 0.0, press: 0.0, moving: true, parent: None,
                visible: [r.x.max(c[0]), r.y.max(c[1]), (r.edges()[2].min(c[2]) - r.x.max(c[0])).max(0.0),
                    (r.edges()[3].min(c[3]) - r.y.max(c[1])).max(0.0)],
                revealing: true, in_growing_row: false, scrolling: false, scrolled: [0.0; 2], virtual_extent: false, live_intent: 0, caret: None, edit_range: None, preedit_range: None, single_line_scroll: 0.0, drag_out: false,
                help: None, description: None, selected: None, level: None, expanded: None, item_selected: false, busy: false, stuck: 0.0, stuck_xy: [0.0; 2], material_fallback: false,
            });
        }
        self.link_elements(&mut elements);
        self.highlight_elements(&mut elements);
        elements
    }

    /// Current [`crate::ScrollPos`] snapshot of the live scroll viewport named `key` (or nearest
    /// enclosing scroll viewport), for [`Tx::read_scroll_offset`](crate::Tx::read_scroll_offset).
    fn scroll_offset_snapshot(&self, key: &str) -> Option<crate::ScrollPos> {
        if key.is_empty() { return None; }
        let i = self.scroll_viewport_on(key, true, true)?;
        if self.subtree_exiting(i) || self.subtree_unmounted(i) { return None; }
        let st = self.scroll.scrolls.get(&self.tree.nodes[i].id)?;
        let offset = [st.x.offset as f32, st.offset as f32 + st.slack.height()];
        let max = [st.x.max as f32, st.max as f32];
        Some(self.build_viewport_scroll_pos(i, offset, max, crate::ScrollSource::None))
    }

    /// Runs queued pick/element/damage/GPU reads and returns whether any callback dirtied commit.
    #[inline]
    pub(super) fn run_pick_reads(&mut self, app: &mut dyn AppDriver, tx: &mut Tx) -> bool {
        let Some(cold) = tx.cold() else { return false };
        if cold.pick_reads.is_empty() && cold.highlight_reads.is_empty() && cold.gpu_resource_reads.is_empty() {
            return false;
        }
        self.run_pick_reads_cold(app, tx)
    }

    #[cold]
    #[inline(never)]
    fn run_pick_reads_cold(&mut self, app: &mut dyn AppDriver, tx: &mut Tx) -> bool {
        self.capture_highlight_read_anchors(tx);
        let mut elements: Option<Vec<ElementInfo>> = None;
        let mut frame_damage: Option<FrameDamage> = None;
        let mut ran_shared = false;
        let mut dirtied = false;
        for read in tx.take_cold(|cold| &mut cold.pick_reads) {
            // Run on the caller's `tx` so callbacks can inspect or replace it (e.g. discarding an
            // earlier `Tx::minimize`), while scoping `live_only`/`local_only` (and restoring commit
            // motion on `live_only`) so neither suppresses outer peer wakes or alters outer motion.
            let outer = (tx.live_only, tx.local_only, tx.commit, tx.asked_motion, tx.motion, tx.follow_edge, tx.color_motion);
            tx.live_only = false;
            tx.local_only = false;
            let mut ran_cb = false;
            let ok = self.run_guarded_handler(app, tx, |this, app, out| {
                use crate::el::PickRead as P;
                match read {
                    P::Element { within, x, y, pick, f } => if let Some(f) = f.take() { ran_cb = true; let v = this.element_at_within(within.as_deref(), x, y, pick); f(app.states(), v, out); },
                    P::Stack { within, x, y, pick, f } => if let Some(f) = f.take() { ran_cb = true; let v = this.elements_at_within(within.as_deref(), x, y, pick); f(app.states(), v, out); },
                    P::TextOffset { key, x, y, f } => if let Some(f) = f.take() { ran_cb = true; if !this.paint.text_rows.is_empty() { this.fill_text_near(); } let v = this.text_offset_at(&key, x, y); f(app.states(), v, out); },
                    P::TextAtIn { within, x, y, nearest, f } => if let Some(f) = f.take() { ran_cb = true; if !this.paint.text_rows.is_empty() { this.fill_text_near(); } let v = this.text_at_in(&within, x, y, nearest); f(app.states(), v, out); },
                    P::TextOffsetOnEdgeLine { key, top, x, f } => if let Some(f) = f.take() { ran_cb = true; if !this.paint.text_rows.is_empty() { this.fill_text_near(); } let v = this.text_offset_on_edge_line(&key, top, x); f(app.states(), v, out); },
                    P::TextLine { key, byte, f } => if let Some(f) = f.take() { ran_cb = true; let v = this.text_line(&key, byte); f(app.states(), v, out); },
                    P::Elements { f } => if let Some(f) = f.take() { ran_cb = true; let v = elements.get_or_insert_with(|| this.elements()); f(app.states(), v, out); },
                    P::FrameDamage { f } => if let Some(f) = f.take() { ran_cb = true; let v = frame_damage.get_or_insert_with(|| this.frame_damage()); f(app.states(), v, out); },
                    P::Layout { key, f } => if let Some(f) = f.take() { ran_cb = true; let v = this.window_layout_now(&key); f(app.states(), v, out); },
                    P::Presented { key, f } => if let Some(f) = f.take() { ran_cb = true; let v = this.presented(&key); f(app.states(), v, out); },
                    P::RevealCaret { key, f } => if let Some(f) = f.take() { ran_cb = true; let v = this.reveal_caret(&key); f(app.states(), v, out); },
                    P::Anchor { key, f } => if let Some(f) = f.take() { ran_cb = true; let v = this.virtual_anchor(&key); f(app.states(), v, out); },
                    P::Anchors { key, limit, f } => if let Some(f) = f.take() { ran_cb = true; let v = this.virtual_anchors(&key, limit); f(app.states(), v, out); },
                    P::ScrollOffset { key, f } => if let Some(f) = f.take() { ran_cb = true; let v = this.scroll_offset_snapshot(&key); f(app.states(), v, out); },
                    P::StaticHtml { opts, f } => if let Some(f) = f.take() { ran_cb = true; let v = crate::runtime::web_export::dispatch_static_html_snapshot(this, opts); f(app.states(), v, out); },
                }
            });
            let (cb_live, stayed_local) = (tx.live_only, tx.stays_local());
            (tx.live_only, tx.local_only) = (outer.0, outer.1);
            if !ok { ran_shared = true; dirtied = true; break; }
            if ran_cb {
                if cb_live { (tx.commit, tx.asked_motion, tx.motion, tx.follow_edge, tx.color_motion) = (outer.2, outer.3, outer.4, outer.5, outer.6); }
                else { self.commit.dirty = true; dirtied = true; }
                if !stayed_local { ran_shared = true; }
            }
        }
        let had_gpu = !self.host.companion.gpu_resources_hosted()
            && tx.cold().is_some_and(|cold| !cold.gpu_resource_reads.is_empty());
        self.run_headless_gpu_resource_reads(app, tx, &mut ran_shared);
        dirtied |= had_gpu;
        if ran_shared { app.notify_state_changed(); }
        // A callback may ask again, but cannot keep this dispatch running indefinitely.
        self.capture_highlight_read_anchors(tx);
        let again = tx.take_cold(|cold| &mut cold.pick_reads);
        if !again.is_empty() { self.frame.pending.cold_mut().pick_reads.extend(again); }
        dirtied
    }

    /// The presented rotation, scale and shadows of the element keyed `key`, exiting or not, as
    /// of the last frame, and whether any spring still moves them. It reads the springs on
    /// demand: nothing runs per frame for it. This is a driver/headless read: running view
    /// functions and handlers do not hold a `Runtime`.
    /// Fade factor in `0.0..=1.0` for node `i`'s [`El::stuck_shadow`]s (`0.0` when not stuck,
    /// ramping linearly over [`sticky::SHADOW_RAMP`] points of sticky shift).
    pub(in crate::runtime) fn stuck_shadow_alpha(&self, i: usize) -> f32 {
        if !self.tree.has_sticky { return 0.0; }
        let stuck = self.scroll.stuck.get(i).copied().unwrap_or([0.0; 2]);
        (sticky::max_stuck(stuck) / sticky::SHADOW_RAMP).min(1.0)
    }

    /// Presented shadows for node `i`: sprung `El::box_shadow`s followed by active
    /// `El::stuck_shadow`s scaled by their current sticky fade, matching paint order.
    pub(crate) fn presented_shadows_at(&self, i: usize) -> Vec<crate::el::Shadow> {
        let n = &self.tree.nodes[i];
        let mut shadows: Vec<_> = n.vis.shadows.iter().enumerate().map(|(k, sh)| {
            let sh = self.shadow_at(n.id, k, sh);
            let mut color = P_SHADOWS.get(k).map_or(sh.color, |&p| self.color(n.id, p, sh.color));
            let la = self.shadow_loop_alpha(n.id, k);
            if la != 1.0 { color = color.alpha(color.a * la); }
            crate::el::Shadow { color, ..sh }
        }).collect();
        for &rs in self.motion.retreating_shadows_of(n.id) {
            let color = self.color(n.id, P_SHADOWS[rs.slot as usize], rs.shadow.color);
            if color.a > 0.0 { shadows.push(crate::el::Shadow { color, ..rs.shadow }); }
        }
        let stuck_k = self.stuck_shadow_alpha(i);
        if stuck_k > 0.0 && let Some(sticky) = &n.sticky {
            shadows.extend(sticky.shadows.iter().map(|&sh| crate::el::Shadow {
                color: sh.color.alpha(sh.color.a * stuck_k),
                ..sh
            }));
        }
        shadows
    }

    /// Presented shadows for every presented node that has at least one, keyed by element path,
    /// for `--tree` JSON.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))] pub(crate) fn presented_shadows_by_path(&self) -> HashMap<String, Vec<crate::el::Shadow>> {
        self.tree.nodes.iter().enumerate().filter_map(|(i, n)| {
            self.scene.presented(n.id)?;
            let shadows = self.presented_shadows_at(i);
            (!shadows.is_empty()).then(|| (n.path.to_string(), shadows))
        }).collect()
    }

    /// Unscaled local first-baseline offset (layout points from the element's top border edge)
    /// for each presented node that produced one, keyed by element path, for `--tree` JSON.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))] pub(crate) fn presented_baselines_by_path(&self) -> HashMap<String, f32> {
        let s = self.env.scale;
        self.tree.nodes.iter().enumerate().filter_map(|(i, n)| {
            self.scene.presented(n.id)?;
            let mounted = self.commit.layout.mounted_node_index(n.id.0) == Some(i);
            let local_b = mounted
                .then(|| self.commit.layout.first_baseline(n.taffy))
                .flatten()
                .or_else(|| {
                    let spec = n.text_spec()?;
                    let flow = n.text_layout()?.view();
                    let base_px = flow.first_baseline()?;
                    let th = commit::text_layout::text_height(spec, flow, s) / s;
                    let ins = self.tree.tables.node_inset(n);
                    let oy = commit::text_layout::text_y(spec, ins[1], n.local.h - ins[3], th);
                    let b = oy + base_px / s;
                    b.is_finite().then_some(b)
                })?;
            Some((n.path.to_string(), local_b))
        }).collect()
    }

    pub fn presented_pose(&self, key: &str) -> Option<Pose> {
        let i = self.presented_index(key)?;
        let n = &self.tree.nodes[i];
        let store = self.scene.store();
        let shadows = self.presented_shadows_at(i);
        let moving = self.rect_springing(i)
            || anchor_ancestors(&self.tree.nodes, i).any(|p| {
                let id = self.tree.nodes[p].id;
                paint_pose_springing(store, id)
                    || self.motion.loop_runs(id, store.node_time(id), self.reduced_motion)
            });
        Some(Pose {
            rotation: self.scene.presented(n.id).map_or(n.vis.rotate, |p| p.transform.rotate),
            rotate_y: presented_rotate_y(&self.scene, n),
            rotate_x: presented_rotate_x(&self.scene, n),
            scale: self.paint.inh_mod_of(self.paint.inh_scratch.get(i)?).scale,
            shadows,
            moving,
        })
    }

    /// Whether the root's own fill is dark, when it has an opaque one (headless `--keys` caps
    /// follow it, so they flip when the app changes theme itself).
    pub(crate) fn backdrop_dark(&self) -> Option<bool> {
        if self.transparent { return None; }
        let n = self.tree.nodes.get(self.tree.app_root())?;
        let c = self.color(n.id, P_FILL, n.vis.fill);
        (c.a > 0.5).then_some(c.luminance() < 0.25)
    }

    /// Returns `(text_ptr_addr, text_capacity)` for the first live mounted input node whose key
    /// equals `key_or_path` or whose path contains `key_or_path`, reading `NodeCold` immutably
    /// without triggering CoW clones.
    pub(crate) fn input_snapshot_buffer(&self, key_or_path: &str) -> Option<(usize, usize)> {
        let present = self.commit.memo.present_len.min(self.tree.nodes.len());
        self.tree.nodes[..present].iter().find_map(|n| {
            let matches =
                n.key.as_deref() == Some(key_or_path) || n.path.as_str().contains(key_or_path);
            if !matches {
                return None;
            }
            let inp = n
                .cold
                .get()
                .and_then(|c| c.rare.get())
                .and_then(|r| r.input.as_deref())?;
            Some((inp.edit.text.as_ptr().addr(), inp.edit.text.capacity()))
        })
    }
}

#[cfg(test)]
thread_local! { static ELEMENTS_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }
#[cfg(test)]
pub(crate) fn count_elements_builds<R>(f: impl FnOnce() -> R) -> (R, usize) {
    ELEMENTS_BUILDS.with(|c| c.set(0));
    let out = f();
    (out, ELEMENTS_BUILDS.with(|c| c.get()))
}
