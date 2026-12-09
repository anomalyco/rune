//! `El::cache` offscreen raster caching: subtree eligibility and state hashing before paint,
//! and bounds/signature sealing when a cached layer closes.
use super::*;
use crate::machine::Effects;

#[cfg(test)]
#[path = "cache_layer_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "cache_layer_scope_tests.rs"]
mod scope_tests;

const CACHE_TAG_NODE: u8 = 1;
const CACHE_TAG_FOCUS: u8 = 2;
const CACHE_TAG_SEL: u8 = 3;
const CACHE_TAG_MARK: u8 = 4;
const CACHE_TAG_BROWSE: u8 = 5;
const CACHE_TAG_SCROLL: u8 = 6;
const CACHE_TAG_INPUT_SCROLL: u8 = 7;

#[derive(Clone, Copy)]
struct FocusFrame<'a> {
    default_ring: Option<usize>,
    keyboard: bool,
    entered_by_keys: bool,
    force_rings: bool,
    path: &'a str,
    last_seg: Option<&'a str>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::runtime) enum ScaleSettle {
    Still(f32),
    Settling { scale: f32, since: f64 },
}

#[derive(Clone, Copy)]
pub(in crate::runtime) struct AnotherFrame;

impl ScaleSettle {
    /// Paint samples the animation clock, not a wall-clock deadline. Continue to
    /// request frames during the interval, including when the clock is slowed.
    #[inline]
    pub(in crate::runtime) fn step(&mut self, scale: f32, now: f64, reset: bool, epsilon: f32, poll: bool) -> Effects<AnotherFrame> {
        let (seen, since) = match *self {
            Self::Still(seen) => (seen, f64::NEG_INFINITY),
            Self::Settling { scale, since } => (scale, since),
        };
        // A real change is a strict comparison, as dev's was: a NaN or infinite scale
        // equals neither, so it never restarts the window.
        let changed = !reset && (scale - seen).abs() > epsilon;
        let since = if reset {
            *self = Self::Still(scale);
            f64::NEG_INFINITY
        } else if changed {
            *self = Self::Settling { scale, since: now };
            now
        } else {
            since
        };
        // Frames follow elapsed time since that change, so nothing compared per frame can
        // extend the window past `STATIC_SCALE_SETTLE`.
        if poll && now - since < STATIC_SCALE_SETTLE { Effects::One(AnotherFrame) } else { Effects::None }
    }
}

#[derive(Clone, Copy, Debug)]
pub(in crate::runtime) enum RasterPhase {
    Live,
    Raster { paint_hash: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::runtime) enum RasterPass {
    Paint { glyph_start: usize },
    Elide { glyphs: usize },
}

/// One `MaterialDraw` recorded relative to a cached layer's origin, `raster_scale`, and outer
/// `effective_opacity`, replayed when the layer is reused (`RasterPass::Elide`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::runtime) struct CachedMaterial {
    pub(in crate::runtime) id: NodeId,
    pub(in crate::runtime) material: crate::SystemMaterial,
    pub(in crate::runtime) params: crate::MaterialParams,
    /// `[x - origin_x, y - origin_y, width, height]` at `raster_scale`.
    pub(in crate::runtime) rel_rect: [f32; 4],
    /// Clamped corner radius at `raster_scale`.
    pub(in crate::runtime) radius: f32,
    pub(in crate::runtime) continuous: bool,
    /// Opacity relative to the cached layer's outer `effective_opacity`.
    pub(in crate::runtime) rel_opacity: f32,
    /// Whether this material had a non-opaque authored fill eligible for Windows Acrylic visuals.
    #[cfg(any(test, all(target_os = "windows", feature = "windows-system-material")))]
    pub(in crate::runtime) windows_backdrop: bool,
}

#[derive(Clone, Debug)]
pub(in crate::runtime) struct NodeCache {
    pub(in crate::runtime) signature: u64,
    pub(in crate::runtime) raster_scale: f32,
    pub(in crate::runtime) scale: ScaleSettle,
    pub(in crate::runtime) env_scale: f32,
    pub(in crate::runtime) phase: RasterPhase,
    pub(in crate::runtime) rel_bounds: [f32; 4],
    pub(in crate::runtime) glyphs: usize,
    pub(in crate::runtime) commit_gen: u64,
    pub(in crate::runtime) has_screen_units: bool,
    /// `El::system_material` draws recorded while painting this cached layer; empty (zero heap
    /// allocation) for cached subtrees with no material elements.
    pub(in crate::runtime) materials: Vec<CachedMaterial>,
}

#[derive(Clone, Copy)]
pub(in crate::runtime) struct ActiveCache {
    pub(in crate::runtime) node_index: usize,
    pub(in crate::runtime) node_id: NodeId,
    pub(in crate::runtime) instance_start: usize,
    pub(in crate::runtime) origin: [f32; 2],
    pub(in crate::runtime) size: [f32; 2],
    /// Rectangular clip outside the cached layer (before isolation cleared `paint_clip`).
    pub(in crate::runtime) outer_clip: [f32; 4],
    pub(in crate::runtime) outer_vis: [f32; 4],
    pub(in crate::runtime) allow_tiled: bool,
    pub(in crate::runtime) vp: [f32; 4],
    pub(in crate::runtime) outer_turn: Option<Turn>,
    pub(in crate::runtime) cur_scale: f32,
    pub(in crate::runtime) scale: ScaleSettle,
    pub(in crate::runtime) env_scale: f32,
    pub(in crate::runtime) effective_opacity: f32,
    pub(in crate::runtime) material_start: usize,
    #[cfg(any(test, all(target_os = "windows", feature = "windows-system-material")))]
    pub(in crate::runtime) windows_material_start: usize,
    /// Everything outside commits that paints the subtree: hover, press, links, an outside
    /// hover group and the window-wide state in `build`'s paint hash.
    pub(in crate::runtime) paint_hash: u64,
    pub(in crate::runtime) pass: RasterPass,
    pub(in crate::runtime) has_screen_units: bool,
}

impl NodeCache {
    #[inline]
    pub(in crate::runtime) fn committed_scale(&mut self, scale: f32, now: f64) -> Option<AnotherFrame> {
        if (scale - self.raster_scale).abs() > 1e-4
            && matches!(self.scale.step(scale, now, false, 1e-4, true), Effects::One(_))
        {
            self.phase = RasterPhase::Live;
            Some(AnotherFrame)
        } else { None }
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(in crate::runtime) fn open(&self, eff_scale: f32, s: f32, settled: bool, now: f64, commit_gen: u64,
        is_resident: bool, scale_motion: ScaleMotion, allow_scale_elide: bool, paint_hash: u64, check: impl FnOnce() -> bool,
        glyph_start: usize) -> (ScaleSettle, RasterPass, Option<AnotherFrame>) {
        let env_same = (s - self.env_scale).abs() <= 1e-4 && !settled;
        let mut scale = self.scale;
        let scale_diff = (eff_scale - self.raster_scale).abs() > 1e-4;
        let same_commit = commit_gen == self.commit_gen;
        let eligible = allow_scale_elide && same_commit && scale_diff && env_same && is_resident && matches!(self.phase, RasterPhase::Raster { .. });
        let pending = scale.step(eff_scale, now, !env_same || !allow_scale_elide, 1e-4, eligible);
        let scale_settling = eligible && (matches!(pending, Effects::One(_)) || scale_motion == ScaleMotion::Moving);
        // A commit can change any paint property. Never use a partial
        // model hash to skip checking the actual emitted draw output.
        let content_same = same_commit && (!scale_diff || scale_settling);
        let can_elide = is_resident
            && matches!(self.phase, RasterPhase::Raster { .. })
            && content_same
            && matches!(self.phase, RasterPhase::Raster { paint_hash: hash } if hash == paint_hash)
            && !check();
        let pass = if can_elide { RasterPass::Elide { glyphs: self.glyphs } } else { RasterPass::Paint { glyph_start } };
        (scale, pass, scale_settling.then_some(AnotherFrame))
    }
}

impl RuntimeCore {
    pub(in crate::runtime) fn prepare_cache_layers(
        &mut self,
        sel_ranges: &[(usize, usize, usize)],
        mark_ranges: &[(usize, usize, usize)],
        default_ring: Option<usize>,
    ) -> u64 {
        let (s, n_nodes) = (self.env.scale, self.tree.nodes.len());
        self.paint.cache_live_scratch.clear();
        self.paint.cache_check_scratch.clear();
        self.paint.cache_paint_scratch.clear();
        self.paint.cache_inside_scratch.clear();
        let mut paint_state_hash = 0u64;
        if self.tree.has_cache {
            use std::hash::{Hash, Hasher};
            let mut h = rune_motion::Fx::default();
            // Window-global visual state only; hover, focus, selection, marks, caret-browse,
            // scroll offsets, and input_scroll fold strictly into the cached subtrees that read
            // them so unrelated interactions preserve `RasterPass::Elide`.
            self.commit.defaults.force_focus_rings.hash(&mut h);
            let ring = self.default_focus_ring();
            let c = ring.color;
            [ring.width, ring.offset, c.r, c.g, c.b, c.a].map(f32::to_bits).hash(&mut h);
            (
                self.paint.srgb_blend,
                self.text.smoothing,
                self.text.families(),
                crate::text::icon::swap_id(),
                self.host.system_reduced_transparency,
                self.env.system_dark,
            )
                .hash(&mut h);
            h.write_u32(s.to_bits());
            h.write_u64(self.frame.live_layout_gen);
            paint_state_hash = h.finish();

            self.paint.cache_live_scratch.resize(n_nodes, false);
            self.paint.cache_check_scratch.resize(n_nodes, false);
            self.paint.cache_paint_scratch.resize(n_nodes, 0);
            // Only cached subtrees read these, so skip everything outside them.
            self.paint.cache_inside_scratch.resize(n_nodes, false);
            for i in 0..n_nodes {
                let n = &self.tree.nodes[i];
                self.paint.cache_inside_scratch[i] = n.vis_flags.cache() || n.parent().is_some_and(|p| self.paint.cache_inside_scratch[p]);
            }
            self.fold_scoped_cache_state(sel_ranges, mark_ranges);
            let focus_frame = self.kbd.focus.path().map(|path| {
                let keyboard = self.kbd.focus.keyboard();
                FocusFrame {
                    default_ring,
                    keyboard,
                    entered_by_keys: self.kbd.focus.entered_by_keys(),
                    force_rings: self.commit.defaults.force_focus_rings,
                    path,
                    last_seg: path.rsplit('/').next(),
                }
            });
            let store = self.scene.store();
            for i in (0..n_nodes).rev() {
                if !self.paint.cache_inside_scratch[i] { continue; }
                let n = &self.tree.nodes[i];
                let live = store.is_node_animating(n.id)
                    // Sticky, anchored, descendant `clip_in_scroll`, and `backdrop_blur` nodes
                    // depend on live viewport/scroll bounds rather than subtree-local origin.
                    || self.sticky_of(i).is_some()
                    || n.above.is_some()
                    || n.vis.cold.get().is_some_and(|vc| {
                        let desc = n.parent().is_some_and(|p| self.paint.cache_inside_scratch[p]);
                        vc.shader.as_ref().is_some_and(|s| s.uses_clock() || s.has_live())
                            || (desc && vc.clip_in_scroll)
                            || (vc.backdrop_blur > 0.0
                                && !self.host.system_reduced_transparency
                                && (desc || !n.vis.shadows.is_empty()))
                    })
                    || (!self.reduced_motion && self.motion.loop_active(n.id, store.node_time(n.id)))
                    || (!self.reduced_motion && !n.hidden && n.vis.cold.get().is_some_and(|vc| vc.dot_cycle.as_deref().is_some_and(crate::DotCycle::has_animated_dots)))
                    || (!self.reduced_motion
                        && self.text.has_animated_icons()
                        && {
                            let el_pb = self
                                .scene
                                .get(n.id, P_ICON_PROGRESS)
                                .map(crate::AnimPlayback::progress)
                                .unwrap_or(n.vis.icon_playback);
                            n.vis.icon.as_ref().is_some_and(|(ic, _)| {
                                let clock = self.paint.icon_playback_clock(n.id, n.id.0, ic.cache_key());
                                let input = crate::text::PlaybackInput { playback: el_pb, clock, reduced_motion: false };
                                self.text.icon_anim_live_with_playback_source(ic, self.t, input)
                            }) || n.text().is_some_and(|t| {
                                t.cold.pills.iter().any(|p| {
                                    p.icon.is_some_and(|ic| {
                                        let scope = super::content::icon::pill_icon_scope(n.id, p.start);
                                        let pb = p.icon_playback.unwrap_or(el_pb);
                                        let key = crate::text::IconCacheKey::Static(ic as *const crate::text::Icon as usize);
                                        let clock = self.paint.icon_playback_clock(n.id, scope, key);
                                        let input = crate::text::PlaybackInput { playback: pb, clock, reduced_motion: false };
                                        self.text.icon_anim_live_with_playback(ic, self.t, input)
                                    })
                                })
                            })
                        })
                    || self.motion.grows.get(&n.id).is_some_and(|g| g.moving())
                    || self.scroll.scrolls.get(&n.id).is_some_and(|st| st.slack.height() != 0.0)
                    || self.motion.reveal_fading(n.id)
                    || self.subtree_exiting(i)
                    || (!self.motion.flying.is_empty() && self.motion.flying.iter().any(|f| f.0 == n.id))
                    || (!self.motion.flights().is_empty() && self.motion.flights().iter().any(|f| f.departs(&n.path, n.key.as_deref()) || f.lands(&n.path, n.key.as_deref())))
                    || n.vis.effect.is_some()
                    // A publication or animation frame can replace texels without moving the
                    // atlas slot, so identical image primitives do not imply identical raster contents.
                    || n.vis.pixels.is_some()
                    || n.vis.web_image.is_some()
                    || n.native_view.is_some()
                    || n.text().is_some_and(|t| t.cold.pills.iter().any(crate::text::PillChip::has_image))
                    || n.vis.surface.is_some()
                    // Native material views (macOS, opt-in Windows) and Wayland compositor blur
                    // regions alter fills, punch shadow holes, and read live ancestor clips, so
                    // draw live while active; fallback-only materials stay cached and replay their
                    // recorded rects on elision.
                    || (n.material.is_some() && self.paint.tracks_native_materials())
                    // Never retain a raster of a secret, even when the field is unfocused.
                    || n.text().is_some_and(|t| t.redacted)
                    || n.input.as_ref().is_some_and(|inp| inp.edit.focused || inp.edit.is_secure())
                    || self.edit.caret_blink.is_target_node(n.id)
                    || n.text().is_some_and(|t| t.cold.advance_in.is_some());
                let check = n.text().is_some_and(|t| t.cold.live.is_some())
                    || n.live.iter().any(|b| !n.vis_flags.cache() || !matches!(b.property, crate::live::Property::Offset | crate::live::Property::Scale));
                self.paint.cache_live_scratch[i] |= live;
                self.paint.cache_check_scratch[i] |= check;
                // Hover, press and link paint land without a commit (an instant track or a
                // pointer move inside one text), so hash what this frame samples.
                let links = n.text().is_some_and(|t| !t.cold.links.is_empty());
                let shape_rev = if self.tree.has_versioned_shapes() {
                    n.vis.cold.get().and_then(|vc| vc.shape_builder.as_ref()).filter(|sb| sb.is_versioned()).map(|sb| sb.effective_rev(self.paint.passive_shape_mode))
                } else {
                    None
                };
                if n.vis.tracks_hover_paint() || n.vis.tracks_hover_scale() || n.vis_flags.hover_group() || n.vis.tracks_press() || n.vis.cold.get().is_some_and(|c| c.group_motion.is_some()) || n.vis.brightness != 1.0 || self.scene.store().has(n.id, P_BRIGHTNESS) || n.vis.rotate_y != 0.0 || self.scene.store().has(n.id, P_ROTATE_Y) || n.handlers.get().is_some_and(|h| h.press_scale.is_some() || h.press_offset.is_some()) || links || shape_rev.is_some() {
                    let mut ph = rune_motion::Fx::default();
                    ph.write_u8(CACHE_TAG_NODE);
                    ph.write_u64(n.id.0);
                    for prop in [P_HOVER, P_GROUP_LIT, P_HOVER_SCALE, P_GROUP_SCALE, P_PRESS, P_PRESS_SCALE, P_PRESS_OX, P_PRESS_OY, P_BRIGHTNESS, P_ROTATE_Y] {
                        ph.write_u32(self.scene.get(n.id, prop).unwrap_or(0.0).to_bits());
                    }
                    if links { self.link_states(i).hash(&mut ph); }
                    if let Some(rev) = shape_rev {
                        ph.write_u64(splitmix64(rev ^ n.id.0.wrapping_mul(0x9e37_79b9_7f4a_7c15)));
                    }
                    // Avalanche before additive sibling folding so shared revisions/high bits cannot cancel.
                    fold_cache_hash(&mut self.paint.cache_paint_scratch, i, ph.finish());
                }
                if let Some(focus) = focus_frame {
                    let mask = self.focus_paint_mask(i, focus);
                    if mask != 0 {
                        let mut fh = rune_motion::Fx::default();
                        fh.write_u8(CACHE_TAG_FOCUS);
                        fh.write_u64(n.id.0);
                        fh.write_u8(mask);
                        fold_cache_hash(&mut self.paint.cache_paint_scratch, i, fh.finish());
                    }
                }
                if let Some(p) = n.parent() {
                    self.paint.cache_paint_scratch[p] = self.paint.cache_paint_scratch[p].wrapping_add(self.paint.cache_paint_scratch[i]);
                    // A lifted descendant draws outside this raster; don't elide its inputs.
                    self.paint.cache_live_scratch[p] |= self.paint.cache_live_scratch[i] || n.vis_flags.raise();
                    self.paint.cache_check_scratch[p] |= self.paint.cache_check_scratch[i] || !n.live.is_empty();
                }
            }
        }
        paint_state_hash
    }

    /// Folds sparse node-scoped selection, marks, collapsed caret-browsing cursor, scroll offsets,
    /// and single-line `input_scroll` offsets into `cache_paint_scratch` strictly for nodes inside
    /// `El::cache` subtrees; the bottom-up walk in [`Self::prepare_cache_layers`] propagates them
    /// up into each enclosing cached layer.
    fn fold_scoped_cache_state(
        &mut self,
        sel_ranges: &[(usize, usize, usize)],
        mark_ranges: &[(usize, usize, usize)],
    ) {
        use std::hash::{Hash, Hasher};
        if !sel_ranges.is_empty() {
            // A selection's colours follow the window's focus (`El::selection_style`).
            let win_focused = self.caret_window_focused();
            for &(idx, a, b) in sel_ranges {
                if self.paint.cache_inside_scratch.get(idx).copied().unwrap_or(false) {
                    let mut sh = rune_motion::Fx::default();
                    sh.write_u8(CACHE_TAG_SEL);
                    sh.write_u64(self.tree.nodes[idx].id.0);
                    (a, b, win_focused).hash(&mut sh);
                    fold_cache_hash(&mut self.paint.cache_paint_scratch, idx, sh.finish());
                }
            }
        } else if self
            .edit
            .selectable
            .phase
            .selection()
            .is_some_and(|sel| sel.far.is_none() && sel.anchor == sel.focus)
            && let Some((fi, byte, aff)) = self.caret_browse_focus_in(&self.tree.nodes)
            && self.paint.cache_inside_scratch.get(fi).copied().unwrap_or(false)
        {
            let blink_armed = self.caret_blink_eligible() && self.host.system_caret_blink.is_some();
            let mut sh = rune_motion::Fx::default();
            sh.write_u8(CACHE_TAG_BROWSE);
            sh.write_u64(self.tree.nodes[fi].id.0);
            (byte, matches!(aff, parley::Affinity::Upstream), blink_armed).hash(&mut sh);
            sh.write_u32(self.edit.caret_blink.alpha().to_bits());
            fold_cache_hash(&mut self.paint.cache_paint_scratch, fi, sh.finish());
        }
        for &(idx, a, b) in mark_ranges {
            if self.paint.cache_inside_scratch.get(idx).copied().unwrap_or(false) {
                let mut sh = rune_motion::Fx::default();
                sh.write_u8(CACHE_TAG_MARK);
                sh.write_u64(self.tree.nodes[idx].id.0);
                (a, b).hash(&mut sh);
                fold_cache_hash(&mut self.paint.cache_paint_scratch, idx, sh.finish());
            }
        }
        for (&id, st) in &self.scroll.scrolls {
            let Some(&idx) = self.tree.node_index.get(&id) else { continue };
            if !self.paint.cache_inside_scratch.get(idx).copied().unwrap_or(false)
                || self.tree.nodes.get(idx).is_none_or(|n| n.id != id)
            {
                continue;
            }
            let mut sh = rune_motion::Fx::default();
            sh.write_u8(CACHE_TAG_SCROLL);
            sh.write_u64(id.0);
            sh.write_u64(st.offset.to_bits());
            sh.write_u64(st.x.offset.to_bits());
            sh.write_u32(u32::from(st.held) | (u32::from(st.pinned()) << 1));
            sh.write_u32(st.slack.height().to_bits());
            fold_cache_hash(&mut self.paint.cache_paint_scratch, idx, sh.finish());
        }
        for (path, &off) in &self.edit.input_scroll {
            let Some(idx) = self.tree.index_of_path(path) else { continue };
            if !self.paint.cache_inside_scratch.get(idx).copied().unwrap_or(false) {
                continue;
            }
            let mut sh = rune_motion::Fx::default();
            sh.write_u8(CACHE_TAG_INPUT_SCROLL);
            sh.write_u64(self.tree.nodes[idx].id.0);
            sh.write_u32(off.to_bits());
            fold_cache_hash(&mut self.paint.cache_paint_scratch, idx, sh.finish());
        }
    }

    /// Bitmask of focus-driven paint states currently active on node `i`, mirroring `build.rs`,
    /// `build/primitives.rs`, and `build/finish.rs`. Evaluates to `0` whenever `i`'s painted
    /// output does not depend on the active focus, including focus movement among unrelated nodes.
    #[inline]
    fn focus_paint_mask(&self, i: usize, f: FocusFrame<'_>) -> u8 {
        let n = &self.tree.nodes[i];
        let mut mask = u8::from(f.default_ring == Some(i));
        if let Some(fc) = n.focus.get() {
            if fc.ring.is_some() {
                if let Some(key) = fc.ring_for.as_deref() {
                    if (fc.ring_always || f.keyboard)
                        && f.last_seg.is_some_and(|seg| element_path::segment_matches_key(seg, key))
                    {
                        mask |= 1 << 1;
                    }
                } else if fc.within {
                    if self.within_ring_active(i, fc, f.entered_by_keys) {
                        mask |= 1 << 2;
                    }
                } else if !f.force_rings
                    && (fc.ring_always || f.keyboard)
                    && self.focus_ring_owner_focused(i)
                {
                    mask |= if fc.ring_always { 1 << 7 } else { 1 << 4 };
                }
            }
            if fc.flat_within && self.focus_within(i) {
                mask |= 1 << 3;
            }
            if mask & (1 << 4) == 0
                && !f.force_rings
                && f.keyboard
                && (fc.fill.is_some() || fc.border.is_some())
                && self.focus_ring_visible(i)
            {
                mask |= 1 << 4;
            }
            if fc.highlight.is_some() && self.highlight_visible(i) {
                mask |= 1 << 5;
            }
        }
        if f.keyboard {
            let vc = n.vis.cold.get();
            let tracks_group = vc.is_none_or(|c| c.group_motion.is_none())
                && (n.group_fade()
                    || vc.is_some_and(|c| {
                        c.group_opacity.is_some()
                            || c.group_fill.is_some()
                            || c.group_border.is_some()
                            || c.group_color.is_some()
                    }));
            if tracks_group && crate::runtime::motion::props::group_focused(true, Some(f.path), n) {
                mask |= 1 << 6;
            }
        }
        mask
    }
}

#[inline]
fn fold_cache_hash(scratch: &mut [u64], idx: usize, raw: u64) {
    let mixed = splitmix64(raw);
    scratch[idx] = scratch[idx].wrapping_add(if mixed == 0 { 1 } else { mixed });
}

#[inline]
fn splitmix64(mut x: u64) -> u64 {
    x ^= x >> 30;
    x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// The device-pixel bounds a cached layer's contents `insts` need, grown from `bounds` (its
/// element's rect): each primitive's reach into an isolated layer, intersected with its clip and
/// turned with any turned scope it sits in.
pub(in crate::runtime) fn cached_bounds(mut bounds: [f32; 4], insts: &[Instance]) -> [f32; 4] {
    let mut turn_stack: Vec<Option<Turn>> = Vec::new();
    for inst in insts {
        if inst.params[1] == crate::render::KIND_LAYER_END {
            turn_stack.pop();
        } else {
            let active_turn = turn_stack.last().copied().flatten();
            let (mut c0, mut c1, mut c2, mut c3) = if inst.params[1] == crate::render::KIND_LAYER {
                let lt = inst.layer_transform();
                let own_turn = lt.map(|lt| Turn::from_layer(lt, inst.rect, NO_CLIP));
                let next = match own_turn {
                    Some(own) => Some(active_turn.map_or(own, |t| t.after(own))),
                    None => active_turn,
                };
                turn_stack.push(next);
                let g = (3.0 * crate::render::layer_blur::sigma(inst.params[2])).ceil();
                let mut r = [inst.rect[0] - g, inst.rect[1] - g, inst.rect[0] + inst.rect[2] + g, inst.rect[1] + inst.rect[3] + g];
                if let Some(own) = own_turn {
                    r = own.bbox(r);
                }
                (
                    r[0].max(inst.clip[0]),
                    r[1].max(inst.clip[1]),
                    r[2].min(inst.clip[2]),
                    r[3].min(inst.clip[3]),
                )
            } else {
                // What it adds to an isolated layer, as `render/layers.rs` sizes one: a
                // band of a big shadow or ring only its window.
                inst.layer_bounds_non_scope()
            };
            if c2 > c0 && c3 > c1 {
                if let Some(t) = active_turn {
                    [c0, c1, c2, c3] = t.bbox([c0, c1, c2, c3]);
                }
                bounds[0] = bounds[0].min(c0);
                bounds[1] = bounds[1].min(c1);
                bounds[2] = bounds[2].max(c2);
                bounds[3] = bounds[3].max(c3);
            }
        }
    }
    bounds
}

impl state::PaintState {
    #[allow(clippy::too_many_arguments)]
    pub(in crate::runtime) fn close_cached_layer(
        &mut self,
        nodes: &[Node],
        instances: &mut Vec<Instance>,
        surfaces: &mut [crate::native_surface::SurfaceDraw],
        marks: &mut Vec<u32>,
        track_marks: bool,
        text: &mut TextSystem,
        commit_gen: u64,
        ac: ActiveCache,
        start: usize,
        surface_start: usize,
        glyph_count: &mut usize,
    ) {
        use std::hash::Hasher;
        let layer_grow = (3.0 * crate::render::layer_blur::sigma(instances[start].params[2])).ceil();
        let glyph_start = match ac.pass {
            RasterPass::Paint { glyph_start } => glyph_start,
            RasterPass::Elide { glyphs } => {
                let entry = self.node_caches.get_mut(&ac.node_id).expect("elided cache entry");
                entry.scale = ac.scale;
                let k = if (ac.cur_scale - entry.raster_scale).abs() <= 1e-4 {
                    1.0
                } else {
                    ac.cur_scale / entry.raster_scale.max(1e-4)
                };
                let b0 = (ac.origin[0] + entry.rel_bounds[0] * k).floor();
                let b1 = (ac.origin[1] + entry.rel_bounds[1] * k).floor();
                let b2 = (ac.origin[0] + entry.rel_bounds[2] * k).ceil();
                let b3 = (ac.origin[1] + entry.rel_bounds[3] * k).ceil();
                let sig = entry.signature;
                // Replay recorded material draws translated to `ac.origin`, scaled by `k`, clipped
                // to the cache's outer clip/viewport, and scaled by outer opacity so
                // `Runtime::system_materials()` and `on_materials` stay complete with zero heap
                // allocations while reusing the cached raster.
                Self::replay_cached_materials(
                    &entry.materials,
                    ac,
                    k,
                    self.max_native_materials,
                    &mut self.materials,
                    &mut self.material_fallbacks,
                    #[cfg(any(test, all(target_os = "windows", feature = "windows-system-material")))]
                    &mut self.windows_material_draws,
                );
                Self::seal_cache_marker(instances, marks, track_marks, start, [b0, b1, (b2 - b0).max(0.0), (b3 - b1).max(0.0)], ac.node_id, sig);
                *glyph_count += glyphs;
                return;
            }
        };

        let mut cached_materials = self.capture_and_filter_cached_materials(ac);

        if instances.len() == start + 1 && surfaces.len() == surface_start {
            instances.pop();
            if track_marks {
                marks.truncate(instances.len());
            }
            self.evict_cache(text, ac.node_id);
            return;
        }

        let bounds = cached_bounds([ac.origin[0], ac.origin[1], ac.origin[0] + ac.size[0], ac.origin[1] + ac.size[1]], &instances[start + 1..]);
        let mut h = rune_motion::Fx::default();
        h.write_u64(ac.node_id.0);
        // Blur is baked into the target, unlike opacity and clipping on the composite.
        h.write_u32(instances[start].params[2].to_bits());
        h.write_u8(self.srgb_blend as u8 | (text.smoothing as u8) << 1);
        h.write_u32(ac.cur_scale.to_bits());
        h.write_u32(ac.size[0].to_bits());
        h.write_u32(ac.size[1].to_bits());
        if let Some(key) = nodes[ac.node_index].vis.cache_key {
            h.write_u8(1);
            h.write_u64(key);
        } else {
            h.write_u8(0);
        }
        // Relative to the layer's origin, every point an instance places included, so a scrolled
        // subtree signs as it did and keeps its raster.
        for inst in &instances[start + 1..] {
            inst.hash_relative(ac.origin, &mut h);
        }
        let b0 = (bounds[0] - layer_grow).floor();
        let b1 = (bounds[1] - layer_grow).floor();
        let b2 = (bounds[2] + layer_grow).ceil();
        let b3 = (bounds[3] + layer_grow).ceil();
        let bw = (b2 - b0).max(0.0);
        let bh = (b3 - b1).max(0.0);
        let fits_mono = bw <= crate::render::MAX_CACHE_DIM as f32 && bh <= crate::render::MAX_CACHE_DIM as f32;
        let is_additive = instances[start].params[0] == crate::render::shader_consts::LAYER_ADDITIVE_PARAM;
        let tileable = ac.allow_tiled && layer_grow == 0.0 && !is_additive
            && instances[start].layer_blend_mode().is_normal()
            && ac.outer_turn.is_none() && crate::render::can_tile_cache_bounds([b0, b1, b2, b3]);
        let fits_tiled = !fits_mono && tileable;
        if !fits_mono && !fits_tiled {
            self.evict_cache(text, ac.node_id);
            let before = instances.len();
            let opacity = instances[start].fill[3];
            crate::render::end_layer(instances, surfaces, marks, start, surface_start);
            if instances.len() < before {
                self.keep.cycles.layer_folded(start, opacity);
            }
            return;
        }
        // Fold snapped-origin subpixel phase for every tile-eligible layer (including `<= 4096 px`
        // layers routed to tiling when over the remaining monolithic budget) so integer scrolls
        // stay warm while fractional phase shifts never mix adjacent tiles.
        if tileable {
            h.write_i64(((ac.origin[0] - b0) * 64.0).round() as i64);
            h.write_i64(((ac.origin[1] - b1) * 64.0).round() as i64);
        }
        let mut sig = h.finish();
        if sig == 0 { sig = 1; }
        let rel_bounds = [b0 - ac.origin[0], b1 - ac.origin[1], b2 - ac.origin[0], b3 - ac.origin[1]];
        let glyphs = *glyph_count - glyph_start;
        let is_tiled = fits_tiled || text.atlas.resident_cache_tiles.contains_key(&ac.node_id.0);
        let is_resident = text.atlas.resident_caches.get(&ac.node_id.0) == Some(&sig)
            && (!is_tiled || crate::render::tiled_cache_resident(
                &text.atlas.resident_cache_tiles, ac.node_id.0, sig, [b0, b1, b2, b3], ac.outer_vis));
        if cached_materials.is_empty()
            && let Some(prev) = self.node_caches.get_mut(&ac.node_id)
        {
            cached_materials = std::mem::take(&mut prev.materials);
            cached_materials.clear();
        }
        self.node_caches.insert(ac.node_id, NodeCache {
            signature: sig,
            raster_scale: ac.cur_scale,
            scale: ac.scale,
            env_scale: ac.env_scale,
            phase: RasterPhase::Raster { paint_hash: ac.paint_hash },
            rel_bounds,
            glyphs,
            commit_gen,
            has_screen_units: ac.has_screen_units,
            materials: cached_materials,
        });
        if is_resident && surfaces.len() == surface_start {
            instances.truncate(start + 1);
        }
        Self::seal_cache_marker(instances, marks, track_marks, start, [b0, b1, bw, bh], ac.node_id, sig);
    }

    /// Finishes a cached layer's marker at `rect`, naming its cache entry and signature, and
    /// closes the layer.
    fn seal_cache_marker(instances: &mut Vec<Instance>, marks: &mut Vec<u32>, track_marks: bool, start: usize, rect: [f32; 4], id: NodeId, sig: u64) {
        let marker = &mut instances[start];
        marker.rect = rect;
        marker.params[3] = 1.0;
        marker.radii = crate::render::pack_u64_f32(id.0);
        marker.uv = crate::render::pack_u64_f32(sig);
        instances.push(Instance::end_layer());
        if track_marks {
            let mark = marks.get(start).copied().unwrap_or(0);
            marks.resize(instances.len(), mark);
        }
    }

    /// Captures materials emitted during a cache's paint pass in cache-local coordinates, then
    /// replays only those whose own box reaches into the cache's outer clip and viewport under the
    /// per-window material cap.
    fn capture_and_filter_cached_materials(&mut self, ac: ActiveCache) -> Vec<CachedMaterial> {
        if self.materials.len() == ac.material_start {
            return Vec::new();
        }
        let mut cached = self
            .node_caches
            .get_mut(&ac.node_id)
            .map_or_else(Vec::new, |prev| std::mem::take(&mut prev.materials));
        cached.clear();
        let inv_opacity = if ac.effective_opacity > 1e-6 { 1.0 / ac.effective_opacity } else { 0.0 };
        #[cfg(any(test, all(target_os = "windows", feature = "windows-system-material")))]
        let win_slice = &self.windows_material_draws[ac.windows_material_start..];
        for draw in &self.materials[ac.material_start..] {
            cached.push(CachedMaterial {
                id: draw.id,
                material: draw.material,
                params: draw.params,
                rel_rect: [
                    draw.rect[0] - ac.origin[0],
                    draw.rect[1] - ac.origin[1],
                    draw.rect[2],
                    draw.rect[3],
                ],
                radius: draw.radius,
                continuous: draw.continuous,
                rel_opacity: (draw.opacity * inv_opacity).clamp(0.0, 1.0),
                #[cfg(any(test, all(target_os = "windows", feature = "windows-system-material")))]
                windows_backdrop: win_slice.iter().any(|w| w.id == draw.id),
            });
        }
        self.materials.truncate(ac.material_start);
        #[cfg(any(test, all(target_os = "windows", feature = "windows-system-material")))]
        self.windows_material_draws.truncate(ac.windows_material_start);
        Self::replay_cached_materials(
            &cached,
            ac,
            1.0,
            self.max_native_materials,
            &mut self.materials,
            &mut self.material_fallbacks,
            #[cfg(any(test, all(target_os = "windows", feature = "windows-system-material")))]
            &mut self.windows_material_draws,
        );
        cached
    }

    #[allow(clippy::too_many_arguments)]
    fn replay_cached_materials(
        cached: &[CachedMaterial],
        ac: ActiveCache,
        k: f32,
        max_native_materials: usize,
        materials: &mut Vec<crate::system_material::MaterialDraw>,
        material_fallbacks: &mut Vec<NodeId>,
        #[cfg(any(test, all(target_os = "windows", feature = "windows-system-material")))]
        windows_material_draws: &mut Vec<crate::system_material::MaterialDraw>,
    ) {
        for m in cached {
            let opacity = (m.rel_opacity * ac.effective_opacity).clamp(0.0, 1.0);
            if opacity <= 0.001 {
                continue;
            }
            let x = ac.origin[0] + m.rel_rect[0] * k;
            let y = ac.origin[1] + m.rel_rect[1] * k;
            let rw = m.rel_rect[2] * k;
            let rh = m.rel_rect[3] * k;
            let edges = [x, y, x + rw, y + rh];
            let in_view = match ac.outer_turn {
                None => helpers::box_reaches_clip(edges, ac.outer_clip, ac.vp),
                Some(t) => helpers::box_reaches_clip(edges, ac.outer_clip, NO_CLIP)
                    && helpers::box_reaches_clip(t.bbox(edges), t.outer_clip, ac.vp),
            };
            if !in_view {
                continue;
            }
            if materials.len() < max_native_materials {
                let replayed = crate::system_material::MaterialDraw {
                    id: m.id,
                    material: m.material,
                    rect: [x, y, rw, rh],
                    radius: m.radius * k,
                    continuous: m.continuous,
                    opacity,
                    params: m.params,
                };
                materials.push(replayed);
                #[cfg(any(test, all(target_os = "windows", feature = "windows-system-material")))]
                if m.windows_backdrop {
                    windows_material_draws.push(replayed);
                }
            } else {
                material_fallbacks.push(m.id);
            }
        }
    }

    fn evict_cache(&mut self, text: &mut TextSystem, id: NodeId) {
        self.node_caches.remove(&id);
        text.atlas.resident_caches.remove(&id.0);
        text.atlas.resident_cache_tiles.remove(&id.0);
    }
}
