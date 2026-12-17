//! Stub `cycle` and `dot_cycle` types/helpers when compiled without `retained-paint`.

use std::convert::Infallible;

use super::*;

#[doc(hidden)] pub mod dot_cycle {
    use super::*;

    /// One visible, unobstructed [`crate::DotCycle`] element eligible for platform Core Animation
    /// offload, in physical device pixels and paint order.
    #[derive(Clone, Debug, PartialEq)]
    #[doc(hidden)] pub struct HostDotCycleDraw {
        #[doc(hidden)] pub id: NodeId,
        #[doc(hidden)] pub rect: [f32; 4],
        #[doc(hidden)] pub clip: [f32; 4],
        #[doc(hidden)] pub color: Color,
        #[doc(hidden)] pub opacity: f32,
        #[doc(hidden)] pub continuous: bool,
        #[doc(hidden)] pub mirror_x: bool,
        #[doc(hidden)] pub spec: crate::DotCycle,
    }

    impl HostDotCycleDraw {
        #[inline]
        #[doc(hidden)] pub fn points(&self, scale: f32) -> ([f64; 4], [f64; 4]) {
            let s = f64::from(scale.max(1e-3));
            (
                self.rect.map(|v| f64::from(v) / s),
                self.clip.map(|v| f64::from(v) / s),
            )
        }
    }

    #[derive(Clone)]
    #[doc(hidden)] pub struct CaDotCandidate {
        #[doc(hidden)] pub after_instance: usize,
    }

    #[derive(Clone, Copy)]
    #[doc(hidden)] pub struct DotCycleSlot {
        #[doc(hidden)] pub first_inst: usize,
        #[doc(hidden)] pub count: usize,
    }

    #[derive(Clone, Copy)]
    #[doc(hidden)] pub struct KeptGpuDot {
        #[doc(hidden)] pub slot: DotCycleSlot,
    }

    #[derive(Clone)]
    #[doc(hidden)] pub struct KeptDotCycle {
        #[doc(hidden)] pub node: usize,
        #[doc(hidden)] pub kind: KeptDotKind,
    }

    #[derive(Clone)]
    #[doc(hidden)] pub enum KeptDotKind {
        Gpu(KeptGpuDot),
        Ca(CaDotCandidate),
    }

    #[doc(hidden)] pub struct DotCyclePaint<'a> {
        #[doc(hidden)] pub i: usize,
        #[doc(hidden)] pub r: [f32; 4],
        #[doc(hidden)] pub w: f32,
        #[doc(hidden)] pub h: f32,
        #[doc(hidden)] pub sc: f32,
        #[doc(hidden)] pub o: f32,
        #[doc(hidden)] pub hairline_alpha: f32,
        #[doc(hidden)] pub effective_opacity: f32,
        #[doc(hidden)] pub base_opacity: f32,
        #[doc(hidden)] pub pinh: &'a Inh,
        #[doc(hidden)] pub pcold: &'a InhCold,
        #[doc(hidden)] pub content_clip: [f32; 4],
        #[doc(hidden)] pub fade: [f32; 4],
        #[doc(hidden)] pub vp: [f32; 4],
        #[doc(hidden)] pub mark: u32,
        #[doc(hidden)] pub isolate: bool,
        #[doc(hidden)] pub in_cache: bool,
        #[doc(hidden)] pub skip_paint: bool,
        #[doc(hidden)] pub in_open_layer: bool,
        #[doc(hidden)] pub loop_vis: bool,
        #[doc(hidden)] pub turn_index: u32,
        #[doc(hidden)] pub direct_shape_turn: Option<(f32, [f32; 2])>,
        #[doc(hidden)] pub cover: Option<(f32, [f32; 2])>,
    }

    /// Samples one dot's opacity factor in `0.0..=1.0` at `clock`, or its frozen pose when `held`.
    #[inline]
    #[doc(hidden)] pub fn sample_dot_opacity(
        dot: &crate::DotCycleDot,
        clock: f64,
        held: bool,
    ) -> f32 {
        match dot.cycle {
            Some(c) if !held => c.sample(clock).clamp(0.0, 1.0),
            Some(c) => c.still.clamp(0.0, 1.0),
            None => dot.still.clamp(0.0, 1.0),
        }
    }

    #[cold]
    #[inline(never)]
    #[doc(hidden)] pub fn emit_gpu_dots(
        out: &mut Vec<Instance>,
        spec: &crate::DotCycle,
        rect_px: [f32; 4],
        mirror_x: bool,
        continuous: bool,
        ink: Color,
        opacity_scale: f32,
        srgb: bool,
        clip: [f32; 4],
        fade: [u32; 4],
        clock: f64,
        reduced_motion: bool,
    ) {
        if !(spec.view.is_finite() && spec.view > 0.0 && rect_px[2] > 0.0 && rect_px[3] > 0.0) {
            return;
        }
        let (ux, uy) = (rect_px[2] / spec.view, rect_px[3] / spec.view);
        let ur = ux.min(uy);
        let held = spec.held(reduced_motion);
        let sampled_clock = spec.sample_clock(clock);
        for dot in spec.dots {
            let (dw, dh) = (dot.size * ux, dot.size * uy);
            if !(dw > 0.0 && dh > 0.0) {
                continue;
            }
            let dot_o = opacity_scale * sample_dot_opacity(dot, sampled_clock, held);
            let fill = blend::flat_base(ink, srgb, ink.a * dot_o < 1.0).map(|c| c * dot_o);
            if fill[3] <= 0.0005 {
                continue;
            }
            let dx = if mirror_x {
                (spec.view - dot.x - dot.size) * ux
            } else {
                dot.x * ux
            };
            let dy = dot.y * uy;
            let rad = (dot.radius * ur).max(0.0);
            let r = if continuous { -rad } else { rad };
            out.push(Instance {
                rect: [rect_px[0] + dx, rect_px[1] + dy, dw, dh],
                radii: [r; 4],
                fill,
                border: [0.0; 4],
                params: [0.0, KIND_RECT, 0.0, dot_o],
                uv: [0.0; 4],
                clip,
                fade,
            });
        }
    }
}

#[inline(always)]
#[doc(hidden)] pub fn valid_stops(_curve: crate::Cycle) -> Option<(f32, f32)> {
    None
}

#[inline(always)]
#[doc(hidden)] pub fn cycle_isolates(
    _n: &Node,
    _held: bool,
    _loop_value: Option<f32>,
) -> bool {
    false
}

#[doc(hidden)] pub struct CycleLayerOpen {
    #[doc(hidden)] pub node: usize,
    #[doc(hidden)] pub layer_start: usize,
    #[doc(hidden)] pub rect: [f32; 4],
    #[doc(hidden)] pub base_own: f32,
    #[doc(hidden)] pub base_opacity: f32,
    #[doc(hidden)] pub pinh_opacity: f32,
    #[doc(hidden)] pub pinh_paint_opacity: f32,
    #[doc(hidden)] pub loop_value: Option<f32>,
    #[doc(hidden)] pub visible: bool,
    #[doc(hidden)] pub loop_vis: bool,
    #[doc(hidden)] pub blocked_layer: bool,
}

#[doc(hidden)] pub struct LeafCycleInfo {
    #[doc(hidden)] pub node: usize,
    #[doc(hidden)] pub primitive_start: usize,
    #[doc(hidden)] pub content_start: usize,
    #[doc(hidden)] pub icon_start: usize,
    #[doc(hidden)] pub o: f32,
    #[doc(hidden)] pub base_own: f32,
    #[doc(hidden)] pub base_opacity: f32,
    #[doc(hidden)] pub pinh_paint_opacity: f32,
    #[doc(hidden)] pub hairline_alpha: f32,
    #[doc(hidden)] pub loop_value: Option<f32>,
    #[doc(hidden)] pub has_area: bool,
    #[doc(hidden)] pub fill_base: [f32; 4],
    #[doc(hidden)] pub border_base_a: f32,
    #[doc(hidden)] pub eligible: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum CaretSlotMode {
    Pulse {
        started: f64,
        period: f64,
    },
    Hard {
        started: f64,
        timing: crate::platform::caret_blink::CaretBlinkTiming,
    },
}

#[doc(hidden)] pub struct CaretPulseSlot {
    #[doc(hidden)] pub node: usize,
    #[doc(hidden)] pub node_id: NodeId,
    #[doc(hidden)] pub target: crate::runtime::selection::blink::CaretFingerprint,
    #[doc(hidden)] pub mode: CaretSlotMode,
    #[doc(hidden)] pub ink: Color,
    #[doc(hidden)] pub opacity: f32,
    #[doc(hidden)] pub srgb: bool,
    #[doc(hidden)] pub fold_scale: f32,
    #[doc(hidden)] pub rects: Vec<(usize, [f32; 4])>,
    #[doc(hidden)] pub invalidated_keep: bool,
}

#[derive(Clone)]
#[doc(hidden)] pub struct IconSlot {
    #[doc(hidden)] pub at: usize,
    #[doc(hidden)] pub node_id: NodeId,
    #[doc(hidden)] pub scope_id: u64,
    #[doc(hidden)] pub ic: crate::text::IconSource,
    #[doc(hidden)] pub sized: (u32, f32),
    #[doc(hidden)] pub origin: [f32; 2],
    #[doc(hidden)] pub draw_side: f32,
    #[doc(hidden)] pub turn: f32,
    #[doc(hidden)] pub facing: crate::text::Facing,
    #[doc(hidden)] pub stroke_scale: f32,
    #[doc(hidden)] pub rate: crate::AnimRate,
    #[doc(hidden)] pub playback: crate::AnimPlayback,
    #[doc(hidden)] pub rect: [f32; 4],
}

#[derive(Default)]
#[doc(hidden)] pub struct CyclePaint {
    #[doc(hidden)] pub paint: u64,
    #[doc(hidden)] pub dot_cycles: Vec<dot_cycle::DotCycleSlot>,
    #[doc(hidden)] pub dot_cycle_count: usize,
    #[doc(hidden)] pub icons: Vec<IconSlot>,
    #[doc(hidden)] pub caret_pulse: Option<CaretPulseSlot>,
    #[doc(hidden)] pub ambient_period: Option<f64>,
    #[doc(hidden)] pub open: Option<Infallible>,
    #[doc(hidden)] pub check_clock: Option<f64>,
    #[doc(hidden)] pub check_t: Option<f64>,
}

impl CyclePaint {
    #[inline(always)]
    #[doc(hidden)] pub fn bump_paint(&mut self) {
        self.paint = self.paint.wrapping_add(1);
    }
    #[inline(always)]
    #[doc(hidden)] pub fn begin(&mut self, _generation: u64) {
        self.paint = self.paint.wrapping_add(1);
        self.dot_cycle_count = 0;
        self.caret_pulse = None;
    }
    #[inline(always)]
    #[doc(hidden)] pub fn record_spliced_shape_range(
        &mut self,
        _range: std::ops::Range<u32>,
    ) {
    }
    #[inline(always)]
    #[doc(hidden)] pub fn other_deadline(&mut self) {}
    #[inline(always)]
    #[doc(hidden)] pub fn record(
        &mut self,
        _node: usize,
        _at: usize,
        _curve: crate::Cycle,
        _style: ([f32; 4], [f32; 4], f32, f32, f32),
        _rect: [f32; 4],
        _has_rewind_target: bool,
    ) {
    }
    #[inline(always)]
    #[doc(hidden)] pub fn has_open_cycle(&self) -> bool {
        false
    }
    #[inline(always)]
    #[doc(hidden)] pub fn observe_node(&mut self, _node: usize, _animated: bool) {}
    #[inline(always)]
    #[doc(hidden)] pub fn drop_slot_for(&mut self, _node: usize) {}
    #[inline(always)]
    #[doc(hidden)] pub fn sync_leaf_hit_scale(
        &mut self,
        _node: usize,
        _effective_opacity: f32,
        _hit_opacity: f32,
    ) {
    }
    #[inline(always)]
    #[doc(hidden)] pub fn record_rotation(
        &mut self,
        _node: usize,
        _node_id: NodeId,
        _at: usize,
        _base_turn: f32,
        _rect: [f32; 4],
        _uv: [f32; 4],
    ) {
    }
    #[inline(always)]
    #[doc(hidden)] pub fn layer_folded(
        &mut self,
        _start: usize,
        _folded_primitives: usize,
        _opacity: f32,
    ) {
    }
    #[inline(always)]
    #[doc(hidden)] pub fn shape_conflicts_with_step_slots(
        &self,
        _i: usize,
        _abs_start: usize,
        _abs_end: usize,
    ) -> bool {
        false
    }
    #[inline(always)]
    #[doc(hidden)] pub fn note_missed(&mut self, _why: &'static str) {}
    #[inline(always)]
    #[doc(hidden)] pub fn record_icon(&mut self, _slot: IconSlot) {}
    #[inline(always)]
    #[doc(hidden)] pub fn open_counter_outer_clip(
        &self,
        _piece_glyphs: usize,
    ) -> Option<[f32; 4]> {
        None
    }
    #[inline(always)]
    #[doc(hidden)] pub fn glyph(&mut self, _quad: [f32; 4], _drawn: bool) {}
    #[inline(always)]
    #[doc(hidden)] pub fn glyph_with(
        &mut self,
        _quad: [f32; 4],
        _drawn: bool,
        _outer_culled: bool,
    ) {
    }
    #[inline(always)]
    #[doc(hidden)] pub fn shift_after(&mut self, _at: usize, _delta: usize) {}
    #[inline(always)]
    #[doc(hidden)] pub fn note_drawn_loop(&mut self, _node: usize) {}
    #[inline(always)]
    #[doc(hidden)] pub fn open_slide_owns(&self, _node: usize) -> bool {
        false
    }
    #[inline(always)]
    #[doc(hidden)] pub fn begin_retained_capture(&mut self) {}
    #[inline(always)]
    #[doc(hidden)] pub fn end_retained_capture(
        &mut self,
        _allow_stationary_direct: bool,
    ) {
    }
    #[inline(always)]
    #[doc(hidden)] pub fn mark_retained_conflict(&mut self) {}
}

#[inline(always)]
#[doc(hidden)] pub fn checking() -> bool {
    false
}
