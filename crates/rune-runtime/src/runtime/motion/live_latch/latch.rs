//! Latching what live sources published into the scene each frame: live text, laid out in
//! place or reflowed once layout assigns its box, and bound values, snapped, animated or
//! patched into the next layout.
use super::*;
use crate::live::{Bound, LatchOp, LiveValue, Property};
use crate::runtime::commit::live_size::{LiveSizePatch, LiveTextReflow, sanitize_live_size};

#[path = "cold.rs"]
mod cold;

#[inline]
fn is_quiet_live_track_bound(bound: &Bound, is_present: bool, exiting_any: bool, scene: &Scene, node_id: NodeId) -> bool {
    let is_off = match bound.property { Property::Opacity => false, Property::Offset => true, _ => return false };
    let not_anim = if is_off {
        !scene.store().is_animating(node_id, prop::OFFSET)
    } else {
        !scene.store().is_animating(node_id, prop::OPACITY)
    };
    is_present
        && not_anim
        && bound.is_tween()
        && bound.enter.is_none()
        && bound.leave.is_none()
        && scene.contains(node_id)
        && !(exiting_any && scene_access::is_exiting_phase(scene, node_id))
}

#[inline]
fn is_plain_single(spec: &TextSpec) -> bool {
    !spec.wrap && !spec.truncate && spec.max_lines == 0 && spec.cold.inline_boxes.is_empty()
        && spec.cold.font_features.is_empty()
        && spec.cold.mono_tab_columns == crate::text::DEFAULT_MONO_TAB_COLUMNS
        && spec.cold.line_height_mode == crate::text::LineHeightMode::Relative
        && spec.cold.word_break == crate::text::WordBreak::Normal
        && !spec.cold.wrap_trailing_spaces
        && spec.cold.text_box_trim == crate::text::TextBoxTrim::None
        && spec.cold.word_spacing == 0.0
        && spec.cold.font_width == crate::text::FontWidth::NORMAL
        && spec.cold.font_synthesis.is_all()
}

#[inline(never)]
fn layout_plain_single(tn: &mut types::NodeText, rare: &mut types::NodeRare, text: &mut TextSystem, scale: f32) {
    let spec: &TextSpec = &tn.spec;
    let tabular_ok = spec.cold.text_indent == 0.0 && spec.cold.hanging_indent.is_none()
        && spec.cold.line_layouts.is_empty()
        && !rare.calibrate_baseline
        && spec.dir() != crate::text::TextDir::Fixed(crate::el::Flow::Rtl);
    if tabular_ok {
        let layout = text.layout_live_tabular_into(&spec.content, spec.style, scale, &mut rare.tabular_layout);
        tn.layout = Some(TextLayout::Single(layout));
    } else {
        rare.tabular_layout = None;
        tn.layout = Some(TextLayout::Single(text.layout_live(&spec.content, spec.style, scale)));
    }
    tn.epoch = text.text_epoch();
}

#[inline]
fn apply_direct<T: rune_motion::Animatable>(scene: &mut Scene, id: NodeId, p: Prop<T>, value: T, snap: bool) {
    if snap { scene_access::snap_mounted(scene, id, p, value); } else { scene_access::set_mounted(scene, id, p, value); }
}

impl timer_wake::FrameState {
    /// Latches live text and bindings on `live` (`NodeLists::live`) slots of `tree`.
    /// Only present slots are mounted in `taffy`; retired exiting slots keep updating their text
    /// in place without touching `taffy`.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn latch_live(
        &mut self,
        tree: &mut types::TreeState,
        live: &[usize],
        frozen_texts: &crate::runtime::selectable::freeze::FrozenMap,
        scene: &mut Scene,
        text: &mut TextSystem,
        taffy: &mut LayoutEngine,
        scale: f32,
        clock: f64,
        pending: bool,
        delay_lead: f64,
        a11y_active: bool,
    ) -> bool {
        self.last_latch_mutated = false;
        self.last_latch_only_direct_fills = false;
        self.last_latch_direct_fills.clear();
        self.last_latch_only_quiet_tracks = false;
        self.last_latch_quiet_tracks.clear();
        self.live.text_latch.clear();
        if !self.live.latch_begin(pending, !self.live_subscriptions.is_empty()) { return false; }
        let (mut active, mut mutated) = (false, false);
        let (mut only_direct_fills, mut only_quiet_tracks, mut only_live_texts) = (true, true, true);
        let (mut text_changed, mut paint_text_changed, mut inline_placed) = (false, false, false);
        if !tree.topo_is_synced() {
            tree.sync_topo();
        }
        let types::TreeLayoutMut {
            nodes, topo, alive, tables, local_overrides, root_origins, exiting_boxes, hidden_boxes,
        } = tree.split_layout_mut();
        let exiting_any = !scene.exiting().is_empty();
        for &i in live {
            if i >= nodes.len() || !alive.get(i >> 6).is_some_and(|&w| (w >> (i & 63)) & 1 != 0) {
                continue;
            }
            let is_present = !nodes[i].geom_flags.is_exiting();
            let (live_dirty, wants_reflow) = {
                let node = &nodes[i];
                let seen = node.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.live_text_seen);
                node.cold.text_ref().map_or((false, false), |tn| {
                    let dirty = tn.spec.cold.live.as_ref().is_some_and(|live| live.is_dirty(seen));
                    (dirty, dirty && tn.spec.cold.live_reflow)
                })
            };
            if live_dirty && !is_present {
                let env = cold::RetiredTextEnv {
                    tables, frozen: frozen_texts, scene, scale,
                    geom: types::NodeGeom::curr(taffy, local_overrides, exiting_boxes, hidden_boxes, root_origins),
                };
                let (changed, a11y) = cold::latch_retired_text(&mut nodes[i], env, text);
                if changed {
                    mutated = true;
                    only_direct_fills = false;
                    only_quiet_tracks = false;
                    only_live_texts = false;
                    paint_text_changed = true;
                    text_changed |= a11y;
                }
            } else if live_dirty {
                let (can_reflow, is_fixed_box) = if wants_reflow {
                    cold::check_live_reflow(taffy, nodes, alive, i, scene, exiting_any)
                } else {
                    (false, false)
                };
                let (mut layout_text_in_place, mut deferred_reflow) = (false, false);
                let (mut node_text_changed, mut has_inline_boxes) = (false, false);
                {
                    let node = &mut nodes[i];
                    let node_id = node.id;
                    if !crate::runtime::selectable::freeze::suppress_frozen_live_node(frozen_texts, node)
                        && let Some(ex) = node.cold.extra_mut()
                        && let Some(tn) = ex.text.as_mut()
                        && let Some(live) = tn.spec.cold.live.clone()
                    {
                        let nc = &mut *ex.cold;
                        let rare = &mut *nc.rare;
                        let seen = &mut rare.live_text_seen;
                        // Commit builds nodes unread and flatten seeds reflowing text; the first read
                        // after a build only attaches the node and must not snap the commit's springs.
                        let attached = seen.is_some();
                        if let Some((live_text, instant)) = live.read_mode(seen) {
                            if tn.spec.source_text() != &*live_text {
                                if !tn.spec.cold.live_reflow && rare.live_placeholder.is_none() {
                                    cold::save_live_placeholder(tn, nc.elided.is_none(), scale, rare);
                                }
                                let old_metrics = (can_reflow && !is_fixed_box && tn.epoch == text.text_epoch() && nc.elided.is_none())
                                    .then(|| single_line_metrics(tn.layout.as_ref(), &tn.spec, scale))
                                    .flatten();
                                let spec = &mut tn.spec;
                                spec.replace_content(crate::el::TextStr::from(&*live_text));
                                spec.remap_inline_boxes_for_live();
                                spec.apply_case();
                                node_text_changed = true;
                                has_inline_boxes = !spec.cold.inline_boxes.is_empty();
                                if is_plain_single(spec) {
                                    layout_plain_single(tn, rare, text, scale);
                                    if can_reflow && !is_fixed_box {
                                        cold::finish_plain_reflow(
                                            &mut self.live_text_reflows, node_id, tn, scene,
                                            cold::PlainReflowArgs { old_metrics, scale, instant, attached },
                                        );
                                    }
                                } else if can_reflow && !is_fixed_box {
                                    // Defer re-wrapping/elision until after Taffy assigns the new box width.
                                    rare.tabular_layout = None;
                                    nc.elided = None;
                                    tn.layout = None;
                                    deferred_reflow = true;
                                    push_live_reflow(&mut self.live_text_reflows, node_id, instant, false);
                                } else {
                                    rare.tabular_layout = None;
                                    layout_text_in_place = true;
                                }
                            } else if can_reflow && instant && attached && scene.store().running() {
                                push_live_reflow(&mut self.live_text_reflows, node_id, true, true);
                            }
                        }
                    }
                    if node_text_changed {
                        mutated = true;
                        only_direct_fills = false;
                        only_quiet_tracks = false;
                        if only_live_texts
                            && !deferred_reflow
                            && !has_inline_boxes
                            && !(exiting_any && scene_access::is_exiting_phase_at(scene, i, node_id))
                        {
                            if self.live.text_latch.nodes.last().is_none_or(|&(_, id)| id != node_id) {
                                self.live.text_latch.nodes.push((i, node_id));
                            }
                        } else {
                            only_live_texts = false;
                        }
                        paint_text_changed = true;
                        node.epoch = crate::runtime::paint::state::next_epoch();
                        if !node.is_secure() && (node.is_implicit_static() || scene.contains(node_id)) { text_changed = true; }
                    }
                    if layout_text_in_place {
                        let geom = types::NodeGeom::curr(taffy, local_overrides, exiting_boxes, hidden_boxes, root_origins);
                        lay_out_text_in_place(text, node, tables, geom, scale);
                    }
                }
                if node_text_changed && has_inline_boxes && !deferred_reflow
                    && taffy.mounted_node_index(nodes[i].id.0) == Some(i)
                {
                    if root_origins.len() < nodes.len() {
                        root_origins.resize(nodes.len(), [0.0; 2]);
                    }
                    place_inline_children(
                        taffy, text, nodes, topo, tables, local_overrides,
                        root_origins, (scene, i, scale),
                    );
                    inline_placed = true;
                }
            }
            let node = &mut nodes[i];
            let needs_mut = match node.cold.get().and_then(|c| c.rare.get()) {
                Some(rare) if !rare.live.is_empty() => {
                    let mut any_dirty = false;
                    for bound in &rare.live {
                        let (op, active_now) = bound.peek_read(&self.live_clock, clock);
                        if op.is_some() { any_dirty = true; break; }
                        if active_now {
                            active = true;
                            mutated = true;
                            only_direct_fills = false;
                            only_live_texts = false;
                            if only_quiet_tracks
                                && !is_quiet_live_track_bound(bound, is_present, exiting_any, scene, node.id)
                            {
                                only_quiet_tracks = false;
                            }
                            bound.attach(&self.live_clock, clock);
                        }
                    }
                    any_dirty
                }
                _ => false,
            };
            if !needs_mut { continue; }
            let node_size = if node.cold.get().and_then(|c| c.rare.get())
                .is_some_and(|r| r.live.iter().any(|b| b.property.is_layout_size() && b.enter.is_some()))
            {
                let geom = types::NodeGeom::curr(taffy, local_overrides, exiting_boxes, hidden_boxes, root_origins);
                read_node_size(geom, node)
            } else {
                (0.0, 0.0)
            };
            let node_id = node.id;
            let vis = &mut node.vis;
            let Some(ex) = node.cold.extra_mut() else { continue };
            let Some(nc) = ex.cold.get_mut_if_some() else { continue };
            let Some(rare) = nc.rare.get_mut_if_some() else { continue };
            let mut want_collapse: Option<bool> = None;
            let mut bump_epoch = false;
            for bound in &mut rare.live {
                let (op, active_now) = bound.read(&self.live_clock, clock);
                let is_range = bound.property == Property::RangeValue;
                let visual_op = op.is_some() && !is_range;
                active |= active_now;
                mutated |= active_now || visual_op;
                if active_now { only_direct_fills = false; }
                if active_now || visual_op { only_live_texts = false; }
                if (active_now || visual_op) && only_quiet_tracks {
                    if active_now && is_quiet_live_track_bound(bound, is_present, exiting_any, scene, node_id) {
                        if op.is_some() {
                            let entry = (i, node_id, bound.property == Property::Offset);
                            if !self.last_latch_quiet_tracks.contains(&entry) {
                                if self.last_latch_quiet_tracks.len() < timer_wake::MAX_DIRECT_FILL_PATCHES {
                                    self.last_latch_quiet_tracks.push(entry);
                                } else {
                                    only_quiet_tracks = false;
                                }
                            }
                        }
                    } else {
                        only_quiet_tracks = false;
                    }
                }
                let Some(op) = op else { continue };
                let no_anim = bound.enter.is_none() && bound.leave.is_none();
                let mut is_direct_fill = false;
                let direct_prop = match bound.property {
                    Property::Fill => Some(P_FILL),
                    Property::Border => Some(P_BORDER),
                    Property::TextColor => Some(P_TEXT),
                    _ => None,
                };
                if let Some(prop_key) = direct_prop {
                    let is_direct = only_direct_fills && is_present && no_anim && !active_now
                        && matches!(op, LatchOp::Set(_) | LatchOp::Snap(_))
                        && scene.contains(node_id)
                        && !(exiting_any && scene_access::is_exiting_phase_at(scene, i, node_id))
                        && !scene.store().is_animating(node_id, prop_key);
                    if is_direct {
                        if self.last_latch_direct_fills.last().is_none_or(|&(_, id)| id != node_id) {
                            self.last_latch_direct_fills.push((i, node_id));
                        }
                        is_direct_fill = true;
                    } else {
                        only_direct_fills = false;
                    }
                } else if !is_range {
                    only_direct_fills = false;
                }
                match (bound.property, op) {
                    (Property::Opacity, LatchOp::Snap(b) | LatchOp::Set(b)) if no_anim => {
                        apply_direct(scene, node_id, prop::OPACITY, f32::decode(b).clamp(0.0, 1.0), matches!(op, LatchOp::Snap(_)));
                    }
                    (Property::Offset, LatchOp::Snap(b) | LatchOp::Set(b)) if no_anim => {
                        let [x, y] = <[f32; 2]>::decode(b);
                        apply_direct(scene, node_id, prop::OFFSET, rune_motion::Vec2::new(x, y), matches!(op, LatchOp::Snap(_)));
                    }
                    (Property::Fill, LatchOp::Snap(b) | LatchOp::Set(b)) if no_anim => {
                        let c = Color::decode(b);
                        if !is_direct_fill || c.a <= 0.0005 {
                            bump_epoch = true;
                        }
                        vis.fill = c;
                        apply_direct(scene, node_id, P_FILL, c, matches!(op, LatchOp::Snap(_)));
                    }
                    _ => {
                        if matches!(
                            bound.property,
                            Property::Fill
                                | Property::TextColor
                                | Property::Border
                                | Property::Shadow
                                | Property::GradientTop
                                | Property::GradientBottom
                        ) && (!is_direct_fill || Color::decode(cold::op_rest_bits(op)).a <= 0.0005) {
                            bump_epoch = true;
                        }
                        let target = cold::BoundTarget {
                            id: node_id, vis: &mut *vis, text: &mut ex.text, a11y: &mut nc.a11y,
                            size: node_size, text_changed: &mut text_changed, a11y_active,
                        };
                        if let Some(c) = self.apply_bound_cold(bound, op, target, scene, delay_lead) {
                            want_collapse = Some(c);
                        }
                    }
                }
            }
            if let Some(c) = want_collapse && node.collapsing() != c {
                node.set_collapsing(c);
                bump_epoch = true;
            }
            if bump_epoch { node.epoch = crate::runtime::paint::state::next_epoch(); }
        }
        if text_changed { self.live_text_gen = self.live_text_gen.wrapping_add(1); }
        if paint_text_changed { self.live_paint_text_gen = self.live_paint_text_gen.wrapping_add(1); }
        if inline_placed { self.live_layout_gen = self.live_layout_gen.wrapping_add(1); }
        let no_reflow_or_size = self.live_text_reflows.is_empty() && self.live_size_patches.is_empty();
        self.last_latch_mutated = mutated || !self.live_text_reflows.is_empty();
        self.last_latch_only_direct_fills = only_direct_fills && !active && !paint_text_changed
            && !inline_placed && no_reflow_or_size && !self.last_latch_direct_fills.is_empty();
        if !self.last_latch_only_direct_fills {
            for &(slot, _) in &self.last_latch_direct_fills {
                nodes[slot].epoch = crate::runtime::paint::state::next_epoch();
            }
            self.last_latch_direct_fills.clear();
        } else if self.last_latch_direct_fills.len() > 1 {
            self.last_latch_direct_fills.sort_unstable_by_key(|&(_, id)| id.0);
            self.last_latch_direct_fills.dedup_by_key(|&mut (_, id)| id.0);
        }
        self.last_latch_only_quiet_tracks = only_quiet_tracks && (active || mutated)
            && !paint_text_changed && !inline_placed && no_reflow_or_size;
        if !self.last_latch_only_quiet_tracks { self.last_latch_quiet_tracks.clear(); }
        self.live.text_latch.only = only_live_texts && !active && paint_text_changed
            && !inline_placed && no_reflow_or_size && !self.live.text_latch.nodes.is_empty();
        if !self.live.text_latch.only {
            self.live.text_latch.nodes.clear();
        } else if self.live.text_latch.nodes.len() > 1 {
            self.live.text_latch.nodes.sort_unstable_by_key(|&(_, id)| id.0);
            self.live.text_latch.nodes.dedup_by_key(|&mut (_, id)| id.0);
        }
        self.live.latch_end(active)
    }
}

#[cold] #[inline(never)]
fn read_node_size(geom: types::NodeGeom<'_>, node: &Node) -> (f32, f32) { geom.size(node) }

/// Unwrapped `(width_bits, height_bits, baseline_bits)` for comparing single-line `live_text_reflow`
/// updates so same-box ticks stay on the zero-layout fast path.
#[cold] #[inline(never)]
fn single_line_metrics(layout: Option<&TextLayout>, spec: &TextSpec, scale: f32) -> Option<(u32, u32, Option<u32>)> {
    let TextLayout::Single(l) = layout? else { return None };
    let w = crate::runtime::commit::text_layout::text_width(l.full_width()) / scale;
    let h = crate::runtime::commit::text_layout::clamped_height(l, spec, scale) / scale;
    let b = l.get(0).map(|line| line.metrics().baseline / scale).filter(|b| b.is_finite());
    Some((w.to_bits(), h.to_bits(), b.map(f32::to_bits)))
}

#[cold] #[inline(never)]
fn push_live_reflow(reflows: &mut Vec<LiveTextReflow>, id: NodeId, instant: bool, snap_only: bool) {
    reflows.push(LiveTextReflow { id, instant, snap_only });
}

#[cold] #[inline(never)]
fn lay_out_text_in_place(text: &mut TextSystem, node: &mut Node, tables: &types::NodeTables, geom: types::NodeGeom<'_>, scale: f32) {
    crate::runtime::commit::relayout::lay_out_live_text_in_place(text, node, tables, geom, scale);
}

#[cold] #[inline(never)]
fn place_inline_children(
    taffy: &mut LayoutEngine, text: &mut TextSystem, nodes: &mut [Node], topo: &[types::SlotTopo],
    tables: &types::NodeTables, overrides: &mut HashMap<NodeId, MRect>, origins: &mut [[f32; 2]],
    ctx: (&mut Scene, usize, f32),
) {
    crate::runtime::commit::inline::place_inline_children_live(
        taffy, text, nodes, topo, tables, overrides, origins, ctx.0, ctx.1, ctx.2,
    );
    taffy.clear_box_written();
}

#[cold] #[inline(never)]
fn apply_color_bound(property: Property, target: cold::BoundTarget<'_>, scene: &mut Scene, anim: cold::BoundAnim, op: LatchOp) {
    // The renderer uses the exact authored colour after its track settles.
    let c = Color::decode(cold::op_rest_bits(op));
    let p = match property {
        Property::Fill => { target.vis.fill = c; P_FILL }
        Property::TextColor => {
            if let Some(tn) = target.text.as_mut() { if tn.spec.color != c { tn.spec.color = c; } }
            else if target.vis.icon.as_ref().is_some_and(|(_, ic)| *ic != c)
                && let Some((_, ic)) = &mut target.vis.cold_mut().icon { *ic = c; }
            P_TEXT
        }
        Property::Border => { target.vis.set_border_color(c); P_BORDER }
        Property::Shadow => {
            if target.vis.shadows.first().is_some_and(|s| s.color != c) { target.vis.cold_mut().shadows.make_mut()[0].color = c; }
            P_SHADOWS[0]
        }
        _ => {
            let k = usize::from(property == Property::GradientBottom);
            if target.vis.gradient.as_deref().is_some_and(|g| g[k] != c)
                && let Some(g) = target.vis.cold_mut().gradient.as_mut().map(std::rc::Rc::make_mut) { g[k] = c; }
            P_GRADIENT[k]
        }
    };
    cold::apply_color_op(scene, target.id, p, anim, op);
}

#[cold] #[inline(never)]
fn apply_size_bound(
    patches: &mut Vec<LiveSizePatch>, springs: &mut bool, bound: &Bound, id: NodeId,
    node_size: (f32, f32), scene: &mut Scene, anim_op: (cold::BoundAnim, LatchOp),
) -> Option<bool> {
    let (anim, op) = anim_op;
    let is_height = bound.property == Property::Height;
    if anim.enter.is_none() {
        if let Some(v) = sanitize_live_size(f32::decode(cold::op_rest_bits(op))) {
            patches.push(LiveSizePatch { id, is_height, value: v });
        }
        return None;
    }
    let p = if is_height { P_LIVE_H } else { P_LIVE_W };
    if bound.is_auto_open() && matches!(op, LatchOp::Snap(b) if sanitize_live_size(f32::decode(b)).is_none()) {
        if let Some(h) = sanitize_live_size(node_size.1) { scene_access::snap_mounted(scene, id, p, h); }
        return Some(false);
    }
    let fallback = scene.get(id, p).unwrap_or(if is_height { node_size.1 } else { node_size.0 });
    let valid = match op {
        LatchOp::Snap(b) | LatchOp::Set(b) | LatchOp::Moving { to: b, .. } => sanitize_live_size(f32::decode(b)).is_some(),
        LatchOp::Pulse { active: a, rest: r, .. } => sanitize_live_size(f32::decode(a)).is_some() && sanitize_live_size(f32::decode(r)).is_some(),
    };
    if !valid { return None; }
    cold::apply_size_op(scene, id, p, anim, op, fallback);
    let running = scene.store().is_animating(id, p);
    if bound.is_auto_open() && !running {
        patches.push(LiveSizePatch::auto(id, is_height));
        return Some(false);
    }
    if running { *springs = true; }
    if let Some(v) = scene.get(id, p).and_then(sanitize_live_size) {
        patches.push(LiveSizePatch { id, is_height, value: v });
    }
    bound.is_auto_size().then_some(true)
}
