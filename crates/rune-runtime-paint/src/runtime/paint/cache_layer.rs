//! `El::cache` offscreen raster caching: subtree eligibility and state hashing before paint,
//! and bounds/signature sealing when a cached layer closes.
#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use std::hash::{Hash, Hasher};

use super::*;
use crate::machine::Effects;

#[doc(hidden)] pub mod close;



const CACHE_TAG_NODE: u8 = 1;
const CACHE_TAG_FOCUS: u8 = 2;
const CACHE_TAG_SEL: u8 = 3;
const CACHE_TAG_MARK: u8 = 4;
const CACHE_TAG_BROWSE: u8 = 5;
const CACHE_TAG_SCROLL: u8 = 6;
const CACHE_TAG_INPUT_SCROLL: u8 = 7;
const CACHE_TAG_PIXELS: u8 = 8;
const CACHE_TAG_CUTOUT: u8 = 9;

#[derive(Clone, Copy)]
#[doc(hidden)] pub struct FocusFrame<'a> {
    default_ring: Option<usize>,
    #[doc(hidden)] pub keyboard: bool,
    entered_by_keys: bool,
    force_rings: bool,
    #[doc(hidden)] pub path: &'a str,
    last_seg: Option<&'a str>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum ScaleSettle {
    Still(f32),
    Settling { scale: f32, since: f64 },
}

#[doc(hidden)] pub use crate::runtime::paint::state::AnotherFrame;

impl ScaleSettle {
    /// Paint samples the animation clock, not a wall-clock deadline. Continue to
    /// request frames during the interval, including when the clock is slowed.
    #[inline]
    #[doc(hidden)] pub fn step(&mut self, scale: f32, now: f64, reset: bool, epsilon: f32, poll: bool) -> Effects<AnotherFrame> {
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
#[doc(hidden)] pub enum RasterPhase {
    Live,
    Raster { paint_hash: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum RasterPass {
    Paint { glyph_start: usize },
    Elide { glyphs: usize },
}

/// One `MaterialDraw` recorded relative to a cached layer's origin, `raster_scale`, and outer
/// `effective_opacity`, replayed when the layer is reused (`RasterPass::Elide`).
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct CachedMaterial {
    #[doc(hidden)] pub id: NodeId,
    #[doc(hidden)] pub material: crate::SystemMaterial,
    #[doc(hidden)] pub params: crate::MaterialParams,
    /// `[x - origin_x, y - origin_y, width, height]` at `raster_scale`.
    #[doc(hidden)] pub rel_rect: [f32; 4],
    /// Clamped corner radius at `raster_scale`.
    #[doc(hidden)] pub radius: f32,
    #[doc(hidden)] pub continuous: bool,
    /// Opacity relative to the cached layer's outer `effective_opacity`.
    #[doc(hidden)] pub rel_opacity: f32,
    /// Whether this material had a non-opaque authored fill eligible for Windows Acrylic visuals.
    #[cfg(any(any(test, feature = "test-helpers"), all(target_os = "windows", feature = "windows-system-material")))]
    #[doc(hidden)] pub windows_backdrop: bool,
}

#[derive(Clone, Debug)]
#[doc(hidden)] pub struct NodeCache {
    #[doc(hidden)] pub signature: u64,
    #[doc(hidden)] pub raster_scale: f32,
    #[doc(hidden)] pub scale: ScaleSettle,
    #[doc(hidden)] pub env_scale: f32,
    #[doc(hidden)] pub phase: RasterPhase,
    #[doc(hidden)] pub rel_bounds: [f32; 4],
    #[doc(hidden)] pub glyphs: usize,
    #[doc(hidden)] pub commit_gen: u64,
    #[doc(hidden)] pub has_screen_units: bool,
    /// True when the last paint emitted an elision-eligible, non-surface cache unelided solely
    /// because its raster signature was not yet resident; cleared once `RasterPass::Elide` runs.
    #[doc(hidden)] pub awaiting_elision: bool,
    /// True when the last paint elided this cached layer to `[Layer, LayerEnd]`.
    #[doc(hidden)] pub elided: bool,
    /// `El::system_material` draws recorded while painting this cached layer; empty (zero heap
    /// allocation) for cached subtrees with no material elements.
    #[doc(hidden)] pub materials: Vec<CachedMaterial>,
    /// Still `(Pixels, generation)` pairs captured while painting this cached layer; empty (zero
    /// heap allocation) when the subtree contains no `Pixels`.
    #[doc(hidden)] pub pixels: Vec<(crate::pixels::Pixels, u64)>,
}

#[derive(Clone, Copy)]
#[doc(hidden)] pub struct ActiveCache {
    #[doc(hidden)] pub node_index: usize,
    #[doc(hidden)] pub node_id: NodeId,
    #[doc(hidden)] pub instance_start: usize,
    #[doc(hidden)] pub origin: [f32; 2],
    #[doc(hidden)] pub size: [f32; 2],
    /// Rectangular clip outside the cached layer (before isolation cleared `paint_clip`).
    #[doc(hidden)] pub outer_clip: [f32; 4],
    #[doc(hidden)] pub outer_vis: [f32; 4],
    #[doc(hidden)] pub allow_tiled: bool,
    #[doc(hidden)] pub vp: [f32; 4],
    #[doc(hidden)] pub outer_turn: Option<Turn>,
    #[doc(hidden)] pub cur_scale: f32,
    #[doc(hidden)] pub scale: ScaleSettle,
    #[doc(hidden)] pub env_scale: f32,
    #[doc(hidden)] pub effective_opacity: f32,
    #[doc(hidden)] pub material_start: usize,
    #[cfg(any(any(test, feature = "test-helpers"), all(target_os = "windows", feature = "windows-system-material")))]
    #[doc(hidden)] pub windows_material_start: usize,
    /// Everything outside commits that paints the subtree: hover, press, links, an outside
    /// hover group and the window-wide state in `build`'s paint hash.
    #[doc(hidden)] pub paint_hash: u64,
    #[doc(hidden)] pub pass: RasterPass,
    #[doc(hidden)] pub has_screen_units: bool,
    #[doc(hidden)] pub atlas_missed: u64,
}

impl NodeCache {
    #[inline]
    #[doc(hidden)] pub fn committed_scale(&mut self, scale: f32, now: f64) -> Option<AnotherFrame> {
        if (scale - self.raster_scale).abs() > 1e-4
            && matches!(self.scale.step(scale, now, false, 1e-4, true), Effects::One(_))
        {
            self.phase = RasterPhase::Live;
            Some(AnotherFrame)
        } else { None }
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn open(&self, eff_scale: f32, s: f32, settled: bool, now: f64, commit_gen: u64,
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

impl PaintCacheLayerCoreExt for RuntimeCore {
    #[inline]
    fn prepare_cache_layers(
        &mut self,
        sel_ranges: &[(usize, usize, usize)],
        mark_ranges: &[(usize, usize, usize)],
        default_ring: Option<usize>,
    ) -> u64 {
        self.paint.cache_live_scratch.clear();
        self.paint.cache_check_scratch.clear();
        self.paint.cache_paint_scratch.clear();
        self.paint.cache_inside_scratch.clear();
        self.paint.cache_pixels.reset();
        if !self.tree.has_cache {
            return 0;
        }
        self.prepare_cache_layers_cold(sel_ranges, mark_ranges, default_ring)
    }

    #[cold]
    #[inline(never)]
    fn prepare_cache_layers_cold(
        &mut self,
        sel_ranges: &[(usize, usize, usize)],
        mark_ranges: &[(usize, usize, usize)],
        default_ring: Option<usize>,
    ) -> u64 {
        let (s, n_nodes) = (self.env.scale, self.tree.slot_cap());
        let mut paint_state_hash = 0u64;
        if self.tree.has_cache {
            let mut h = rune_motion::Fx::default();
            // Window-global visual state only; hover, focus, selection, marks, caret-browse,
            // scroll offsets, and input_scroll fold strictly into the cached subtrees that read
            // them so unrelated interactions preserve `RasterPass::Elide`.
            self.commit.defaults.force_focus_rings.hash(&mut h);
            self.commit
                .defaults
                .foreground
                .map(|c| [c.r, c.g, c.b, c.a].map(f32::to_bits))
                .hash(&mut h);
            let ring = self.default_focus_ring();
            let c = ring.color;
            [ring.width, ring.offset, c.r, c.g, c.b, c.a].map(f32::to_bits).hash(&mut h);
            (
                self.paint.srgb_blend,
                self.text.smoothing,
                self.text.text_tuning().key_bits(),
                self.text.families(),
                crate::text::icon::swap_id(),
                self.host.system_reduced_transparency,
                self.host.blur_allowed(),
                self.host.system_invert_colors,
                self.env.system_dark,
            )
                .hash(&mut h);
            h.write_u32(s.to_bits());
            h.write_u64(self.frame.live_layout_gen);
            paint_state_hash = h.finish();

            self.paint.cache_live_scratch.clear_and_resize(n_nodes);
            self.paint.cache_check_scratch.clear_and_resize(n_nodes);
            self.paint.cache_paint_scratch.resize(n_nodes, 0);
            // Only cached subtrees read these, so skip everything outside them.
            self.paint.cache_inside_scratch.clear_and_resize(n_nodes);
            for i in iter_all_slots(&self.tree) {
                let n = self.tree.node(i);
                let inside = n.vis_flags.cache() || n.parent().is_some_and(|p| self.paint.cache_inside_scratch[p]);
                self.paint.cache_inside_scratch.set(i, inside);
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
            let menu_held = self.menu_held_input();
            let store = self.scene.store();
            let flying_set = FlyingSet::from_flying(&self.motion.flying);
            let mut rev = RevAllSlots::new(&self.tree);
            while let Some(i) = rev.next(&self.tree) {
                if !self.paint.cache_inside_scratch[i] { continue; }
                let n = self.tree.node(i);
                let pixels_sig = n.vis.pixels.as_ref().map(crate::pixels::Pixels::cache_signature);
                let live = store.is_node_animating(n.id)
                    // Sticky, anchored, descendant `clip_in_scroll`, and `backdrop_blur` nodes
                    // depend on live viewport/scroll bounds rather than subtree-local origin.
                    || self.sticky_of(i).is_some()
                    || n.above.is_some()
                    || n.vis.cold.get().is_some_and(|vc| {
                        let desc = n.parent().is_some_and(|p| self.paint.cache_inside_scratch[p]);
                        vc.shader.as_ref().is_some_and(|s| s.uses_clock() || s.has_live() || s.has_textures())
                            || (desc && vc.clip_in_scroll)
                            || (vc.backdrop_blur > 0.0
                                && self.host.backdrop_blur_allowed()
                                && (desc || !n.vis.shadows.is_empty() || self.motion.has_retreating_shadows(n.id)))
                    })
                    || self.motion.loop_runs(n.id, store.node_time(n.id), self.reduced_motion)
                    || (!n.hidden() && n.vis.cold.get().is_some_and(|vc| vc.dot_cycle.as_deref().is_some_and(|d| !d.held(self.reduced_motion) && d.has_animated_dots())))
                    || (!self.reduced_motion
                        && crate::runtime::hooks::node_has_live_animated_icon(
                            &mut self.text,
                            &self.scene,
                            &self.paint,
                            self.t,
                            n,
                        ))
                    || self.motion.grows.get(&n.id).is_some_and(|g| g.moving())
                    || self.scroll.scrolls.get(&n.id).is_some_and(|st| st.slack.height() != 0.0)
                    || self.motion.reveal_fading(n.id)
                    || self.subtree_exiting(i)
                    || flying_set.contains(n.id)
                    || (!self.motion.flights().is_empty() && self.motion.flights().iter().any(|f| f.departs(&n.path, n.key.as_deref()) || f.lands(&n.path, n.key.as_deref())))
                    || n.vis.effect.is_some()
                    // Animated images advance frames without changing the handle; still `Pixels`
                    // fold their lock-free `(id, generation)` into `cache_paint_scratch` below.
                    || matches!(pixels_sig, Some(None))
                    || n.vis.web_image.is_some()
                    || n.native_view.is_some()
                    || n.text().is_some_and(|t| t.cold.pills.iter().any(crate::text::PillChip::has_image))
                    || n.vis.has_surface()
                    // Native material views (macOS, opt-in Windows) and Wayland compositor blur
                    // regions alter fills, punch shadow holes, and read live ancestor clips, so
                    // draw live while active; fallback-only materials stay cached and replay their
                    // recorded rects on elision.
                    || (n.material.is_some() && self.paint.tracks_native_materials())
                    // Never retain a raster of a secret, even when the field is unfocused.
                    || n.text().is_some_and(|t| t.redacted)
                    || n.input.as_ref().is_some_and(|inp| inp.edit.focused || menu_held == Some(i) || inp.edit.is_secure() || self.motion.launches().placeholder_alpha(n.id, self.t, self.reduced_motion) < 1.0)
                    || self.edit.text_drag.drop_caret_for(&n.path).is_some()
                    || self.edit.caret_blink.is_target_node(n.id)
                    || n.text().is_some_and(|t| t.cold.advance_in.is_some());
                let check = n.text().is_some_and(|t| t.cold.live.is_some())
                    || n.live.iter().any(|b| !n.vis_flags.cache() || !matches!(b.property, crate::live::Property::Offset | crate::live::Property::Scale));
                self.paint.cache_live_scratch.or_assign(i, live);
                self.paint.cache_check_scratch.or_assign(i, check);
                // Hover, press and link paint land without a commit (an instant track or a
                // pointer move inside one text), so hash what this frame samples.
                let links = n.text().is_some_and(|t| !t.cold.links.is_empty());
                let span_hovers = n.text().is_some_and(|t| !t.cold.span_hovers.is_empty());
                let shape_rev = if self.tree.has_versioned_shapes() {
                    n.vis.cold.get().and_then(|vc| vc.shape_builder.as_ref()).filter(|sb| sb.is_versioned()).map(|sb| sb.effective_rev(self.paint.passive_shape_mode))
                } else {
                    None
                };
                if n.vis.tracks_hover_paint() || n.vis.tracks_hover_scale() || n.vis_flags.hover_group() || n.vis.tracks_press() || n.vis.cold.get().is_some_and(|c| c.group_motion.is_some()) || n.vis.brightness != 1.0 || self.scene.store().has(n.id, P_BRIGHTNESS) || n.vis.rotate_y != 0.0 || self.scene.store().has(n.id, P_ROTATE_Y) || n.vis.rotate_x != 0.0 || self.scene.store().has(n.id, P_ROTATE_X) || self.scene.store().has(n.id, P_CONIC_ANGLE) || self.scene.store().has(n.id, P_DASH_PHASE) || n.has_press_scale() || n.handlers.get().is_some_and(|h| h.press_offset.is_some()) || links || span_hovers || shape_rev.is_some() {
                    let raw = tagged_hash(CACHE_TAG_NODE, n.id.0, |ph| {
                        for prop in [P_HOVER, P_GROUP_LIT, P_HOVER_SCALE, P_GROUP_SCALE, P_PRESS, P_PRESS_SCALE, P_PRESS_SCALE_Y, P_PRESS_OX, P_PRESS_OY, P_BRIGHTNESS, P_ROTATE_Y, P_ROTATE_X, P_CONIC_ANGLE, P_DASH_PHASE] {
                            ph.write_u32(self.scene_get(n.id, prop).unwrap_or(0.0).to_bits());
                        }
                        if links { self.link_states(i).hash(ph); }
                        if span_hovers { self.span_hover_state(i).hash(ph); }
                        if let Some(rev) = shape_rev {
                            ph.write_u64(splitmix64(rev ^ n.id.0.wrapping_mul(0x9e37_79b9_7f4a_7c15)));
                        }
                    });
                    // Avalanche before additive sibling folding so shared revisions/high bits cannot cancel.
                    fold_cache_hash(&mut self.paint.cache_paint_scratch, i, raw);
                }
                if let Some(e) = n.vis.cold.rare_extra_get()
                    && !e.cutouts.is_empty()
                    && let Some(raw) = crate::runtime::motion::props::live_cutouts_hash(&self.scene, n.id, e.cutouts.len())
                {
                    let tagged = tagged_hash(CACHE_TAG_CUTOUT, n.id.0, |ch| ch.write_u64(raw));
                    fold_cache_hash(&mut self.paint.cache_paint_scratch, i, tagged);
                }
                if let Some(Some((px_id, px_gen))) = pixels_sig {
                    let raw = tagged_hash(CACHE_TAG_PIXELS, n.id.0, |ph| {
                        ph.write_u64(px_id);
                        ph.write_u64(px_gen);
                    });
                    fold_cache_hash(&mut self.paint.cache_paint_scratch, i, raw);
                }
                if let Some(focus) = focus_frame {
                    let mask = self.focus_paint_mask(i, focus);
                    if mask != 0 {
                        let raw = tagged_hash(CACHE_TAG_FOCUS, n.id.0, |fh| fh.write_u8(mask));
                        fold_cache_hash(&mut self.paint.cache_paint_scratch, i, raw);
                    }
                }
                if let Some(p) = n.parent() {
                    self.paint.cache_paint_scratch[p] = self.paint.cache_paint_scratch[p].wrapping_add(self.paint.cache_paint_scratch[i]);
                    // A lifted descendant draws outside this raster; don't elide its inputs.
                    let child_live = self.paint.cache_live_scratch[i] || n.vis_flags.raise();
                    let child_check = self.paint.cache_check_scratch[i] || !n.live.is_empty();
                    self.paint.cache_live_scratch.or_assign(p, child_live);
                    self.paint.cache_check_scratch.or_assign(p, child_check);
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
        if !sel_ranges.is_empty() {
            // A selection's colours follow the window's focus (`El::selection_style`).
            let win_focused = self.caret_window_focused();
            for &(idx, a, b) in sel_ranges {
                if self.paint.cache_inside_scratch.get(idx).copied().unwrap_or(false) {
                    let raw = tagged_hash(CACHE_TAG_SEL, self.tree.node(idx).id.0, |sh| (a, b, win_focused).hash(sh));
                    fold_cache_hash(&mut self.paint.cache_paint_scratch, idx, raw);
                }
            }
        } else if self
            .edit
            .selectable
            .phase
            .selection()
            .is_some_and(|sel| sel.far.is_none() && sel.anchor == sel.focus)
            && self.caret_browsing_focused_host().is_some_and(|h| self.caret_browse_caret_visible(h))
            && let Some((fi, byte, aff)) = self.caret_browse_focus_in_tree()
            && self.paint.cache_inside_scratch.get(fi).copied().unwrap_or(false)
        {
            let blink_armed = self.caret_blink_eligible() && self.host.system_caret_blink.is_some();
            let pulse_armed = blink_armed && !self.reduced_motion;
            let raw = tagged_hash(CACHE_TAG_BROWSE, self.tree.node(fi).id.0, |sh| {
                (byte, matches!(aff, crate::text::Affinity::Upstream), blink_armed, pulse_armed).hash(sh);
                sh.write_u32(self.edit.caret_blink.alpha().to_bits());
            });
            fold_cache_hash(&mut self.paint.cache_paint_scratch, fi, raw);
        }
        for &(idx, a, b) in mark_ranges {
            if self.paint.cache_inside_scratch.get(idx).copied().unwrap_or(false) {
                let raw = tagged_hash(CACHE_TAG_MARK, self.tree.node(idx).id.0, |sh| (a, b).hash(sh));
                fold_cache_hash(&mut self.paint.cache_paint_scratch, idx, raw);
            }
        }
        for (&id, st) in &self.scroll.scrolls {
            let Some(idx) = self.tree.slot_of_id(id) else { continue };
            if !self.paint.cache_inside_scratch.get(idx).copied().unwrap_or(false)
                || self.tree.get_node(idx).is_none_or(|n| n.id != id)
            {
                continue;
            }
            let raw = tagged_hash(CACHE_TAG_SCROLL, id.0, |sh| {
                sh.write_u64(st.offset.to_bits());
                sh.write_u64(st.x.offset.to_bits());
                sh.write_u32(u32::from(st.held) | (u32::from(st.pinned()) << 1));
                sh.write_u32(st.slack.height().to_bits());
            });
            fold_cache_hash(&mut self.paint.cache_paint_scratch, idx, raw);
        }
        for (path, &off) in &self.edit.input_scroll {
            let Some(idx) = self.tree.index_of_path(path) else { continue };
            if !self.paint.cache_inside_scratch.get(idx).copied().unwrap_or(false) {
                continue;
            }
            let raw = tagged_hash(CACHE_TAG_INPUT_SCROLL, self.tree.node(idx).id.0, |sh| sh.write_u32(off.to_bits()));
            fold_cache_hash(&mut self.paint.cache_paint_scratch, idx, raw);
        }
    }

    /// Bitmask of focus-driven paint states currently active on node `i`, mirroring `build.rs`,
    /// `build/primitives.rs`, and `build/finish.rs`. Evaluates to `0` whenever `i`'s painted
    /// output does not depend on the active focus, including focus movement among unrelated nodes.
    #[inline]
    fn focus_paint_mask(&self, i: usize, f: FocusFrame<'_>) -> u8 {
        let n = self.tree.node(i);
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
                            || c.group_radius.is_some()
                            || c.group_color.is_some()
                    }));
            if tracks_group && crate::runtime::motion::props::group_focused(true, Some(f.path), n) {
                mask |= 1 << 6;
            }
        }
        mask
    }

    fn node_has_live_animated_icon_impl(
        text: &mut crate::text::TextSystem,
        scene: &rune_motion::Scene,
        paint: &super::state::PaintState,
        t: f64,
        n: &Node,
    ) -> bool {
        if !text.has_animated_icons() {
            return false;
        }
        let el_pb = scene_access::get_custom(scene, n.id, P_ICON_PROGRESS)
            .map(crate::AnimPlayback::progress)
            .unwrap_or(n.vis.icon_playback);
        n.vis.icon.as_ref().is_some_and(|(ic, _)| {
            let clock = paint.icon_playback_clock(n.id, n.id.0, ic.cache_key());
            let input = crate::text::PlaybackInput {
                playback: el_pb,
                clock,
                reduced_motion: false,
            };
            text.icon_anim_live_with_playback_source(ic, t, input)
        }) || n.text().is_some_and(|ts| {
            ts.cold.pills.iter().any(|p| {
                p.icon.is_some_and(|ic| {
                    let scope = super::content::icon::pill_icon_scope(n.id, p.start);
                    let pb = p.icon_playback.unwrap_or(el_pb);
                    let key = crate::text::IconCacheKey::Static(ic as *const crate::text::Icon as usize);
                    let clock = paint.icon_playback_clock(n.id, scope, key);
                    let input = crate::text::PlaybackInput {
                        playback: pb,
                        clock,
                        reduced_motion: false,
                    };
                    text.icon_anim_live_with_playback(ic, t, input)
                })
            })
        })
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintCacheLayerCoreExt {
    fn prepare_cache_layers(&mut self, sel_ranges: &[(usize, usize, usize)], mark_ranges: &[(usize, usize, usize)], default_ring: Option<usize>) -> u64;
    fn prepare_cache_layers_cold(&mut self, sel_ranges: &[(usize, usize, usize)], mark_ranges: &[(usize, usize, usize)], default_ring: Option<usize>) -> u64;
    fn fold_scoped_cache_state(&mut self, sel_ranges: &[(usize, usize, usize)], mark_ranges: &[(usize, usize, usize)]);
    fn focus_paint_mask(&self, i: usize, f: FocusFrame<'_>) -> u8;
    fn node_has_live_animated_icon_impl(text: &mut crate::text::TextSystem, scene: &rune_motion::Scene, paint: &super::state::PaintState, t: f64, n: &Node) -> bool;
}

#[inline]
fn tagged_hash(tag: u8, id: u64, write: impl FnOnce(&mut rune_motion::Fx)) -> u64 {
    let mut h = rune_motion::Fx::default();
    h.write_u8(tag);
    h.write_u64(id);
    write(&mut h);
    h.finish()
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

const FLYING_INLINE_CAP: usize = 8;

/// SipHash-backed membership index over active `motion.flying` node IDs.
/// Stores up to 8 distinct IDs inline on the stack with zero heap allocation,
/// spilling to `std::collections::HashSet` (SipHash) when more are present.
pub(super) enum FlyingSet {
    Empty,
    Inline { len: u8, ids: [NodeId; FLYING_INLINE_CAP] },
    Set(std::collections::HashSet<NodeId>),
}

impl FlyingSet {
    #[inline]
    pub(super) fn from_flying(flying: &[(NodeId, MRect)]) -> Self {
        match flying.split_first() {
            Some((&(first, _), rest)) => Self::from_non_empty(first, rest),
            None => Self::Empty,
        }
    }

    #[cold]
    #[inline(never)]
    fn from_non_empty(first: NodeId, rest: &[(NodeId, MRect)]) -> Self {
        let mut ids = [first; FLYING_INLINE_CAP];
        let mut len = 1usize;
        for (idx, &(id, _)) in rest.iter().enumerate() {
            if ids[..len].contains(&id) {
                continue;
            }
            if len == FLYING_INLINE_CAP {
                let mut set = std::collections::HashSet::with_capacity(
                    FLYING_INLINE_CAP + (rest.len() - idx),
                );
                set.extend(ids);
                set.extend(rest[idx..].iter().map(|&(n, _)| n));
                return Self::Set(set);
            }
            ids[len] = id;
            len += 1;
        }
        Self::Inline { len: len as u8, ids }
    }

    #[inline]
    pub(super) fn contains(&self, id: NodeId) -> bool {
        match self {
            Self::Empty => false,
            Self::Inline { len, ids } => ids[..usize::from(*len)].contains(&id),
            Self::Set(set) => set.contains(&id),
        }
    }
}

/// The device-pixel bounds a cached layer's contents `insts` need, grown from `bounds` (its
/// element's rect): each primitive's reach into an isolated layer, intersected with its clip and
/// turned with any turned scope it sits in.
#[doc(hidden)] pub fn cached_bounds(mut bounds: [f32; 4], insts: &[Instance]) -> [f32; 4] {
    let mut turn_stack: Vec<Option<Turn>> = Vec::new();
    for inst in insts {
        if inst.kind() == Some(crate::render::Kind::LayerEnd) {
            turn_stack.pop();
        } else {
            let active_turn = turn_stack.last().copied().flatten();
            let (mut c0, mut c1, mut c2, mut c3) = if inst.kind() == Some(crate::render::Kind::Layer) {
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
