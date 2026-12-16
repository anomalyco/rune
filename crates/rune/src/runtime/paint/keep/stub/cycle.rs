//! Stub `cycle` and `dot_cycle` types/helpers when compiled without `retained-paint`.

use std::convert::Infallible;

use super::*;

pub(in crate::runtime::paint) mod dot_cycle {
    use super::*;

    /// One visible, unobstructed [`crate::DotCycle`] element eligible for platform Core Animation
    /// offload, in physical device pixels and paint order.
    #[derive(Clone, Debug, PartialEq)]
    pub(crate) struct HostDotCycleDraw {
        pub(crate) id: NodeId,
        pub(crate) rect: [f32; 4],
        pub(crate) clip: [f32; 4],
        pub(crate) color: Color,
        pub(crate) opacity: f32,
        pub(crate) continuous: bool,
        pub(crate) mirror_x: bool,
        pub(crate) spec: crate::DotCycle,
    }

    impl HostDotCycleDraw {
        #[inline]
        pub(crate) fn points(&self, scale: f32) -> ([f64; 4], [f64; 4]) {
            let s = f64::from(scale.max(1e-3));
            (
                self.rect.map(|v| f64::from(v) / s),
                self.clip.map(|v| f64::from(v) / s),
            )
        }
    }

    #[derive(Clone)]
    pub(in crate::runtime) struct CaDotCandidate {
        pub(in crate::runtime::paint) after_instance: usize,
    }

    #[derive(Clone, Copy)]
    pub(in crate::runtime::paint) struct DotCycleSlot {
        pub(in crate::runtime::paint) first_inst: usize,
        pub(in crate::runtime::paint) count: usize,
    }

    #[derive(Clone, Copy)]
    pub(in crate::runtime::paint) struct KeptGpuDot {
        pub(in crate::runtime::paint) slot: DotCycleSlot,
    }

    #[derive(Clone)]
    pub(in crate::runtime::paint) struct KeptDotCycle {
        pub(in crate::runtime::paint) node: usize,
        pub(in crate::runtime::paint) kind: KeptDotKind,
    }

    #[derive(Clone)]
    pub(in crate::runtime::paint) enum KeptDotKind {
        Gpu(KeptGpuDot),
        Ca(CaDotCandidate),
    }

    pub(in crate::runtime::paint) struct DotCyclePaint<'a> {
        pub(in crate::runtime::paint) i: usize,
        pub(in crate::runtime::paint) r: [f32; 4],
        pub(in crate::runtime::paint) w: f32,
        pub(in crate::runtime::paint) h: f32,
        pub(in crate::runtime::paint) sc: f32,
        pub(in crate::runtime::paint) o: f32,
        pub(in crate::runtime::paint) hairline_alpha: f32,
        pub(in crate::runtime::paint) effective_opacity: f32,
        pub(in crate::runtime::paint) base_opacity: f32,
        pub(in crate::runtime::paint) pinh: &'a Inh,
        pub(in crate::runtime::paint) pcold: &'a InhCold,
        pub(in crate::runtime::paint) content_clip: [f32; 4],
        pub(in crate::runtime::paint) fade: [f32; 4],
        pub(in crate::runtime::paint) vp: [f32; 4],
        pub(in crate::runtime::paint) mark: u32,
        pub(in crate::runtime::paint) isolate: bool,
        pub(in crate::runtime::paint) in_cache: bool,
        pub(in crate::runtime::paint) skip_paint: bool,
        pub(in crate::runtime::paint) in_open_layer: bool,
        pub(in crate::runtime::paint) loop_vis: bool,
        pub(in crate::runtime::paint) turn_index: u32,
        pub(in crate::runtime::paint) direct_shape_turn: Option<(f32, [f32; 2])>,
        pub(in crate::runtime::paint) cover: Option<(f32, [f32; 2])>,
    }

    /// Samples one dot's opacity factor in `0.0..=1.0` at `clock`, or its frozen pose when `held`.
    #[inline]
    pub(in crate::runtime::paint) fn sample_dot_opacity(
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
    pub(in crate::runtime::paint::keep) fn emit_gpu_dots(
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
pub(in crate::runtime::paint) fn valid_stops(_curve: crate::Cycle) -> Option<(f32, f32)> {
    None
}

#[inline(always)]
pub(in crate::runtime::paint) fn cycle_isolates(
    _n: &Node,
    _held: bool,
    _loop_value: Option<f32>,
) -> bool {
    false
}

pub(in crate::runtime::paint) struct CycleLayerOpen {
    pub(in crate::runtime::paint) node: usize,
    pub(in crate::runtime::paint) layer_start: usize,
    pub(in crate::runtime::paint) rect: [f32; 4],
    pub(in crate::runtime::paint) base_own: f32,
    pub(in crate::runtime::paint) base_opacity: f32,
    pub(in crate::runtime::paint) pinh_opacity: f32,
    pub(in crate::runtime::paint) pinh_paint_opacity: f32,
    pub(in crate::runtime::paint) loop_value: Option<f32>,
    pub(in crate::runtime::paint) visible: bool,
    pub(in crate::runtime::paint) loop_vis: bool,
    pub(in crate::runtime::paint) blocked_layer: bool,
}

pub(in crate::runtime::paint) struct LeafCycleInfo {
    pub(in crate::runtime::paint) node: usize,
    pub(in crate::runtime::paint) primitive_start: usize,
    pub(in crate::runtime::paint) content_start: usize,
    pub(in crate::runtime::paint) icon_start: usize,
    pub(in crate::runtime::paint) o: f32,
    pub(in crate::runtime::paint) base_own: f32,
    pub(in crate::runtime::paint) base_opacity: f32,
    pub(in crate::runtime::paint) pinh_paint_opacity: f32,
    pub(in crate::runtime::paint) hairline_alpha: f32,
    pub(in crate::runtime::paint) loop_value: Option<f32>,
    pub(in crate::runtime::paint) has_area: bool,
    pub(in crate::runtime::paint) fill_base: [f32; 4],
    pub(in crate::runtime::paint) border_base_a: f32,
    pub(in crate::runtime::paint) eligible: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::runtime::paint) enum CaretSlotMode {
    Pulse {
        started: f64,
        period: f64,
    },
    Hard {
        started: f64,
        timing: crate::platform::caret_blink::CaretBlinkTiming,
    },
}

pub(in crate::runtime::paint) struct CaretPulseSlot {
    pub(in crate::runtime::paint) node: usize,
    pub(in crate::runtime::paint) node_id: NodeId,
    pub(in crate::runtime::paint) target: crate::runtime::selection::blink::CaretFingerprint,
    pub(in crate::runtime::paint) mode: CaretSlotMode,
    pub(in crate::runtime::paint) ink: Color,
    pub(in crate::runtime::paint) opacity: f32,
    pub(in crate::runtime::paint) srgb: bool,
    pub(in crate::runtime::paint) fold_scale: f32,
    pub(in crate::runtime::paint) rects: Vec<(usize, [f32; 4])>,
    pub(in crate::runtime::paint) invalidated_keep: bool,
}

#[derive(Clone)]
pub(in crate::runtime) struct IconSlot {
    pub(in crate::runtime) at: usize,
    pub(in crate::runtime) node_id: NodeId,
    pub(in crate::runtime) scope_id: u64,
    pub(in crate::runtime) ic: crate::text::IconSource,
    pub(in crate::runtime) sized: (u32, f32),
    pub(in crate::runtime) origin: [f32; 2],
    pub(in crate::runtime) draw_side: f32,
    pub(in crate::runtime) turn: f32,
    pub(in crate::runtime) facing: crate::text::Facing,
    pub(in crate::runtime) stroke_scale: f32,
    pub(in crate::runtime) rate: crate::AnimRate,
    pub(in crate::runtime) playback: crate::AnimPlayback,
    pub(in crate::runtime) rect: [f32; 4],
}

#[derive(Default)]
pub(in crate::runtime) struct CyclePaint {
    pub(super) paint: u64,
    pub(in crate::runtime::paint) dot_cycles: Vec<dot_cycle::DotCycleSlot>,
    pub(in crate::runtime::paint) dot_cycle_count: usize,
    pub(in crate::runtime::paint) icons: Vec<IconSlot>,
    pub(in crate::runtime::paint) caret_pulse: Option<CaretPulseSlot>,
    pub(in crate::runtime) ambient_period: Option<f64>,
    pub(in crate::runtime::paint) open: Option<Infallible>,
    pub(in crate::runtime) check_clock: Option<f64>,
    pub(in crate::runtime) check_t: Option<f64>,
}

impl CyclePaint {
    #[inline(always)]
    pub(in crate::runtime) fn bump_paint(&mut self) {
        self.paint = self.paint.wrapping_add(1);
    }
    #[inline(always)]
    pub(in crate::runtime) fn begin(&mut self, _generation: u64) {
        self.paint = self.paint.wrapping_add(1);
        self.dot_cycle_count = 0;
        self.caret_pulse = None;
    }
    #[inline(always)]
    pub(in crate::runtime::paint) fn record_spliced_shape_range(
        &mut self,
        _range: std::ops::Range<u32>,
    ) {
    }
    #[inline(always)]
    pub(in crate::runtime) fn other_deadline(&mut self) {}
    #[inline(always)]
    pub(in crate::runtime) fn record(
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
    pub(in crate::runtime::paint) fn has_open_cycle(&self) -> bool {
        false
    }
    #[inline(always)]
    pub(in crate::runtime::paint) fn observe_node(&mut self, _node: usize, _animated: bool) {}
    #[inline(always)]
    pub(in crate::runtime::paint) fn drop_slot_for(&mut self, _node: usize) {}
    #[inline(always)]
    pub(in crate::runtime::paint) fn sync_leaf_hit_scale(
        &mut self,
        _node: usize,
        _effective_opacity: f32,
        _hit_opacity: f32,
    ) {
    }
    #[inline(always)]
    pub(in crate::runtime) fn record_rotation(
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
    pub(in crate::runtime) fn layer_folded(
        &mut self,
        _start: usize,
        _folded_primitives: usize,
        _opacity: f32,
    ) {
    }
    #[inline(always)]
    pub(in crate::runtime::paint) fn shape_conflicts_with_step_slots(
        &self,
        _i: usize,
        _abs_start: usize,
        _abs_end: usize,
    ) -> bool {
        false
    }
    #[inline(always)]
    pub(in crate::runtime) fn note_missed(&mut self, _why: &'static str) {}
    #[inline(always)]
    pub(in crate::runtime) fn record_icon(&mut self, _slot: IconSlot) {}
    #[inline(always)]
    pub(in crate::runtime::paint) fn open_counter_outer_clip(
        &self,
        _piece_glyphs: usize,
    ) -> Option<[f32; 4]> {
        None
    }
    #[inline(always)]
    pub(in crate::runtime) fn glyph(&mut self, _quad: [f32; 4], _drawn: bool) {}
    #[inline(always)]
    pub(in crate::runtime) fn glyph_with(
        &mut self,
        _quad: [f32; 4],
        _drawn: bool,
        _outer_culled: bool,
    ) {
    }
    #[inline(always)]
    pub(in crate::runtime::paint) fn shift_after(&mut self, _at: usize, _delta: usize) {}
    #[inline(always)]
    pub(in crate::runtime::paint) fn note_drawn_loop(&mut self, _node: usize) {}
    #[inline(always)]
    pub(in crate::runtime::paint) fn open_slide_owns(&self, _node: usize) -> bool {
        false
    }
    #[inline(always)]
    pub(in crate::runtime::paint) fn begin_retained_capture(&mut self) {}
    #[inline(always)]
    pub(in crate::runtime::paint) fn end_retained_capture(
        &mut self,
        _allow_stationary_direct: bool,
    ) {
    }
    #[inline(always)]
    pub(in crate::runtime::paint) fn mark_retained_conflict(&mut self) {}
}

#[inline(always)]
pub(crate) fn checking() -> bool {
    false
}
