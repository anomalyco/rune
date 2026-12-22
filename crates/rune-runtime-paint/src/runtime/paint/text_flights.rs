//! Text flights drawn as an overlay of glyph instances, from their source text to their landed text.
#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::*;

impl PaintStateTextFlightsExt for state::PaintState {
    /// All destination rectangles below come from this frame's completed growth/scroll build.
    /// The overlay only writes draw instances, never layout or app state.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn draw_text_flights(
        &mut self,
        flights: &mut Vec<TextFlight>,
        tree: &types::TreeState,
        geom: types::NodeGeom<'_>,
        scene: &Scene,
        text: &mut TextSystem,
        images: &mut crate::pixels::ImageAtlas,
        instances: &mut Vec<Instance>,
        s: f32,
        now: f64,
        reduced: bool,
        viewport: (f32, f32),
    ) -> bool {
        if flights.is_empty() {
            return false;
        }
        self.draw_text_flights_cold(flights, tree, geom, scene, text, images, instances, s, now, reduced, viewport)
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn draw_text_flights_cold(
        &mut self,
        flights: &mut Vec<TextFlight>,
        tree: &types::TreeState,
        geom: types::NodeGeom<'_>,
        scene: &Scene,
        text: &mut TextSystem,
        images: &mut crate::pixels::ImageAtlas,
        instances: &mut Vec<Instance>,
        s: f32,
        now: f64,
        reduced: bool,
        viewport: (f32, f32),
    ) -> bool {
        let srgb = self.srgb_blend;
        let viewport = [0.0, 0.0, viewport.0, viewport.1];
        let outlines_gen = text.atlas.outlines.generation();
        flights.retain(|f| f.outline_generation == outlines_gen
            && tree.walk_nodes().any(|(_, n)| f.lands(&n.path, n.key.as_deref())
                && !matches!(scene_access::phase(scene, n.id), Some(PresencePhase::Exiting { .. }))));
        flights.retain_mut(|f| {
            let Some((i, n)) = tree.walk_nodes().find(|(_, n)| f.lands(&n.path, n.key.as_deref())) else { return true };
            let (Some(spec), Some(layout)) = (&n.text(), n.text_layout().and_then(TextLayout::single)) else { return false };
            // Both ends are measured by their laid-out text, so a destination box wider than its
            // text (a body stretched across a column) doesn't scale the flight.
            let (target, origin) = text_extent(geom.inset(n), spec, TextFlow::Single(layout), self.drawn[i], s);
            let keep = !f.measure(target, now, reduced);
            // Land sub-quantum size residuals before snapping both edges. Otherwise a settled
            // height can alternate by one quantum while its still-moving top crosses the grid.
            let quantum = 1.0 / (64.0 * s);
            if (f.presented.w - target.w).abs() < quantum { f.presented.w = target.w; }
            if (f.presented.h - target.h).abs() < quantum { f.presented.h = target.h; }
            let edges = f.presented.edges().map(|v| grid(v, s));
            f.presented = MRect::new(edges[0], edges[1], edges[2] - edges[0], edges[3] - edges[1]);
            let p = f.progress(now, reduced);
            let (source_alpha, target_alpha) = f.alphas(target, now, reduced);
            let actual_clip = screen_clip_of(n.parent(), &self.inh_scratch, &self.inh_mods, &self.inh_clips, &self.inh_cold, &self.turn_scratch).map(|v| v / s);
            let actual_clip = [actual_clip[0].max(0.0), actual_clip[1].max(0.0), actual_clip[2].min(viewport[2]), actual_clip[3].min(viewport[3])];
            let current = f.presented;
            let zoom = current.w / f.source.w;
            let start_clip = [current.x + (f.source_clip[0] - f.source.x) * zoom,
                current.y + (f.source_clip[1] - f.source.y) * zoom,
                current.x + (f.source_clip[2] - f.source.x) * zoom,
                current.y + (f.source_clip[3] - f.source.y) * zoom];
            // A travelling overlay is above the composer and the growing bubble's mask. Using
            // that destination mask here can hide the text before it has reached the bubble.
            // The normal ancestor clip takes over only once the flight has landed.
            let end_clip = viewport;
            let clip = std::array::from_fn(|j| start_clip[j] + (end_clip[j] - start_clip[j]) * p);
            f.clip = if reduced { actual_clip } else { clip };
            f.source_alpha = source_alpha;
            f.target_alpha = target_alpha;
            let final_fade = n.parent().and_then(|p| self.inh_scratch.get(p)).map_or([0.0; 4], |h| self.inh_cold_of(h).fade.map(|v| v / s));
            let fade = [0.0; 4];
            if self.is_snapshot() {
                if source_alpha > 0.0 || target_alpha > 0.0 {
                    self.snapshot_warn("text_flight", n.key.as_deref());
                }
                return keep;
            }
            if source_alpha > 0.0 {
                let source_rect = if reduced { f.source } else { current };
                let source_clip = if reduced { f.source_clip } else { clip };
                for q in &f.glyphs {
                    instances.push(transformed(*q, f.source, source_rect, f.scale, source_alpha, source_clip, fade));
                }
            }
            self.glyph_scratch.clear();
            text.set_glyph_inks(spec.color, &[]);
            text.set_emit(text.moving_emit());
            if let Some(tab) = n.cold.get().and_then(|c| c.tabular_layout.as_deref()) {
                text.glyphs_for_tabular(tab, [origin[0] * s, origin[1] * s], 1.0, false, f32::NEG_INFINITY..f32::INFINITY, &mut self.glyph_scratch);
            } else {
                text.glyphs_for_layout(layout, s, [origin[0] * s, origin[1] * s], false, &mut self.glyph_scratch);
            }
            text.set_emit(crate::text::outline::Emit::Atlas);
            for q in &self.glyph_scratch {
                let Some(q) = glyph_or_image(q, text, images, premul(spec.color, 1.0, srgb), NO_CLIP, [0.0; 4]) else { continue };
                instances.push(transformed(q, target, current, s, target_alpha,
                    if reduced { actual_clip } else { clip }, if reduced { final_fade } else { fade }));
            }
            keep
        });
        !flights.is_empty()
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintStateTextFlightsExt {
    fn draw_text_flights(&mut self, flights: &mut Vec<TextFlight>, tree: &types::TreeState, geom: types::NodeGeom<'_>, scene: &Scene, text: &mut TextSystem, images: &mut crate::pixels::ImageAtlas, instances: &mut Vec<Instance>, s: f32, now: f64, reduced: bool, viewport: (f32, f32)) -> bool;
    fn draw_text_flights_cold(&mut self, flights: &mut Vec<TextFlight>, tree: &types::TreeState, geom: types::NodeGeom<'_>, scene: &Scene, text: &mut TextSystem, images: &mut crate::pixels::ImageAtlas, instances: &mut Vec<Instance>, s: f32, now: f64, reduced: bool, viewport: (f32, f32)) -> bool;
}
