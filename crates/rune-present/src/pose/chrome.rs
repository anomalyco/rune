//! Declarative vertical native scrollbar chrome specification, arm-time slot binding, pure
//! fractional-DPI device-pixel evaluator, and separate GPU chrome submission accounting.

use bytemuck::Zeroable as _;
use rune_motion::{NodeId, Rect};
use rune_paint::{Instance, Kind};

use super::PoseRejectReason;
use crate::geom::PresentRect;
use crate::types::sanitize_scale;

/// Maximum bounded scroll-chrome GPU instances patched per `PoseOnly` frame (e.g. one vertical
/// native thumb and one future overview lens; zero heap allocation).
pub const POSE_MAX_CHROME_QUADS: usize = 2;

/// Exact GPU payload size of one patched `Instance` record (`128 B`).
pub const POSE_CHROME_QUAD_BYTES: u64 = core::mem::size_of::<Instance>() as u64;

const _: () = assert!(POSE_CHROME_QUAD_BYTES == 128);

#[inline]
fn opt_instance_bytes_eq(a: &Option<Instance>, b: &Option<Instance>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => bytemuck::bytes_of(x) == bytemuck::bytes_of(y),
        _ => false,
    }
}

/// One validated whole-instance GPU chrome patch in the static prefix or suffix strictly outside
/// the posed retained range (`slot < retained_start || slot >= retained_end`).
#[derive(Clone, Copy, Debug)]
pub struct PoseChromeQuad {
    /// Final instance-buffer index in `[0..prefix_end)` or `[retained_end..total_instances)`.
    pub slot: u32,
    /// Authoritative 128-byte device-pixel `Kind::Rect` instance for this frame.
    pub instance: Instance,
    /// Original unscaled premultiplied RGBA base fill at `opacity == 1.0` (from `blend::flat_base`),
    /// applied directly via `base_fill * opacity` so opacity updates stay bit-exact with normal paint.
    pub base_fill: [f32; 4],
}

impl PartialEq for PoseChromeQuad {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.slot == other.slot
            && bytemuck::bytes_of(&self.instance) == bytemuck::bytes_of(&other.instance)
            && bytemuck::bytes_of(&self.base_fill) == bytemuck::bytes_of(&other.base_fill)
    }
}

impl Default for PoseChromeQuad {
    #[inline]
    fn default() -> Self {
        Self {
            slot: 0,
            instance: Instance::zeroed(),
            base_fill: [0.0; 4],
        }
    }
}

impl PoseChromeQuad {
    /// Constructs a [`PoseChromeQuad`] carrying its authoritative unscaled `base_fill`.
    #[inline]
    pub const fn from_base_fill(slot: u32, instance: Instance, base_fill: [f32; 4]) -> Self {
        Self {
            slot,
            instance,
            base_fill,
        }
    }

    /// Returns a copy of this chrome quad with its premultiplied `fill` and `params[3]` computed
    /// directly from `self.base_fill` at `opacity` (zero division ULP drift).
    #[inline]
    pub fn with_opacity(mut self, opacity: f32) -> Option<Self> {
        self.instance = scale_thumb_instance_opacity(self.instance, self.base_fill, opacity)?;
        Some(self)
    }

    /// Updates this chrome quad's premultiplied `fill` and `params[3]` in place from
    /// `self.base_fill` at `opacity`, returning `true` when valid and updated.
    #[inline]
    pub fn set_opacity(&mut self, opacity: f32) -> bool {
        let Some(updated) = scale_thumb_instance_opacity(self.instance, self.base_fill, opacity)
        else {
            return false;
        };
        self.instance = updated;
        true
    }

    /// Sets `self.base_fill` and updates premultiplied `fill` and `params[3]` in place to
    /// `opacity` using the exact normal-paint multiplication formula (zero division ULP drift).
    #[inline]
    pub fn set_opacity_with_base(&mut self, base_fill: [f32; 4], opacity: f32) -> bool {
        let Some(updated) = scale_thumb_instance_opacity(self.instance, base_fill, opacity) else {
            return false;
        };
        self.base_fill = base_fill;
        self.instance = updated;
        true
    }
}

/// Applies `opacity` (`0.0..=1.0`) directly onto a plain `Kind::Rect` thumb instance from its
/// unscaled premultiplied `base_fill` (matching normal paint + `Instance::scale_opacity` bit-for-bit,
/// without ever dividing by arm-time opacity).
#[inline]
fn scale_thumb_instance_opacity(
    template: Instance,
    base_fill: [f32; 4],
    opacity: f32,
) -> Option<Instance> {
    if template.kind() != Some(Kind::Rect)
        || template.fade != [0; 4]
        || !opacity.is_finite()
        || !base_fill.iter().all(|v| v.is_finite())
    {
        return None;
    }
    let target = opacity.clamp(0.0, 1.0);
    let mut inst = template;
    if target <= 0.001 {
        inst.fill = [0.0; 4];
        inst.border = [0.0; 4];
        inst.params[3] = 0.0;
    } else if target == 1.0 {
        if base_fill[3] <= 0.0 {
            return None;
        }
        inst.fill = base_fill;
        inst.border = [0.0; 4];
        inst.params[3] = 1.0;
    } else {
        if base_fill[3] <= 0.0 {
            return None;
        }
        inst.fill = base_fill.map(|v| v * target);
        inst.border = [0.0; 4];
        inst.params[3] = target;
    }
    Some(inst)
}

/// GPU payload summary returned by one submitted `PoseOnly` draw, keeping the 16-byte content
/// projection uniform write strictly separate from bounded scroll-chrome instance patches.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PoseSubmit {
    /// `true` when the 16-byte content projection uniform was written.
    pub wrote_projection: bool,
    /// Number of changed 128-byte chrome quads written to `Renderer::instances` (`0..=2`).
    pub chrome_quads_written: u32,
    /// Total payload bytes written for scroll-chrome patches (`chrome_quads_written * 128`).
    pub chrome_bytes_written: u64,
}

impl PoseSubmit {
    /// Summary for a pure 16-byte content projection write with zero chrome patches.
    pub const PROJECTION_ONLY: Self = Self {
        wrote_projection: true,
        chrome_quads_written: 0,
        chrome_bytes_written: 0,
    };

    /// Builds a [`PoseSubmit`] summary for `wrote_projection` and `chrome_quads_written` changed
    /// 128-byte chrome instances.
    #[inline]
    pub const fn with_chrome_quads(wrote_projection: bool, chrome_quads_written: u32) -> Self {
        Self {
            wrote_projection,
            chrome_quads_written,
            chrome_bytes_written: (chrome_quads_written as u64)
                .saturating_mul(POSE_CHROME_QUAD_BYTES),
        }
    }
}

/// Certified style and layout parameters for one declarative vertical native scrollbar attached
/// to a retained scroll viewport.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VerticalNativeChromeSpec {
    /// Viewport drawn size `[width, height]` in logical points at arm time.
    pub viewport_size: [f32; 2],
    /// Maximum scroll offset `[max_x, max_y]` in logical points at arm time.
    pub max_scroll: [f32; 2],
    /// Track press-strip width (`ScrollBarStyle::strip()`).
    pub strip_width: f32,
    /// Current drawn thumb width in points (`width` or `hover_width`).
    pub thumb_width: f32,
    /// Widest thumb width in points (`width.max(hover_width)`).
    pub widest_width: f32,
    /// Thumb gap from the viewport's outer side (`track.edge`).
    pub edge_gap: f32,
    /// Leading vertical track offset (`track.top`).
    pub top_offset: f32,
    /// Trailing cross-axis track offset (`track.end`).
    pub end_offset: f32,
    /// Symmetrical vertical track end margin (`track.inset`).
    pub inset: f32,
    /// Minimum thumb length along the track (`track.min_thumb`, clear border included).
    pub min_thumb: f32,
    /// Transparent end border subtracted from the drawn pill (`track.border`).
    pub clear_border: f32,
    /// Device pixels per point for whole-pixel thumb sizing/truncation (`track.pixels`, or `0.0`).
    pub device_pixels: f32,
    /// `true` when placed beside the viewport in reserved gutter room rather than over its edge.
    pub gutter: bool,
    /// `true` when the thumb centres across its strip.
    pub centered: bool,
    /// `true` when pointer presses bind only to the moving thumb slot rather than the full track.
    pub thumb_only: bool,
    /// `true` when the viewport lays out right-to-left (`Direction::Rtl`), placing the bar on the left.
    pub rtl: bool,
}

/// Certified arm-time binding between one vertical native scrollbar's suffix paint/hit slots and
/// its retained scroll viewport owner.
#[derive(Clone, Copy, Debug)]
pub struct ArmedScrollChrome {
    pub spec: VerticalNativeChromeSpec,
    /// Root-space `f64` origin `(x, y)` of the outer scroll-area wrapper in `Scene`.
    pub outer_origin: [f64; 2],
    /// Inherited painter translation `[pinh.dx, pinh.dy]` in logical points on the chrome subtree.
    pub pinh_dxy: [f32; 2],
    /// Inherited rigid pixel-snap translation `[pinh.rigid[0], pinh.rigid[1]]` in logical points.
    pub pinh_rigid: [f32; 2],
    /// Effective rectangular clip `[x0, y0, x1, y1]` in logical points applied to chrome hit targets.
    pub hit_clip_pt: [f32; 4],
    /// Sanitized DPI scale at arm time.
    pub dpi_scale: f32,
    /// Exact logical vertical scroll offset (`ScrollPos.offset[1]`) painted at arm time.
    pub arm_logical_scroll_y: f32,
    /// Baked drawn vertical scroll offset (`content.base_scroll_offset.y`) synced to presenter at arm.
    pub arm_base_scroll_y: f32,
    /// Whether the scrollbar runs in overlay mode (`ShowMode::Overlay` or overlay system preference).
    pub overlay: bool,
    /// Node IDs of `"scroll-bar"`, `"thumb-slot"`, `"thumb"`, and the interactive drag target
    /// (`"press-strip"`, `"scroll-bar"`, or `"thumb-slot"`).
    pub track_node: NodeId,
    pub slot_node: NodeId,
    pub thumb_node: NodeId,
    pub press_node: NodeId,
    /// Proven index in `PresentBridge::base_instances` (`>= z_slot`, suffix) of the single
    /// `"thumb"` `Kind::Rect` quad, or `None` when `!shows` (`NoOverflow`) at arm time.
    pub base_thumb_slot: Option<u32>,
    /// Immutable 128-byte template `Instance` captured from `"thumb"` on the arm frame.
    pub thumb_template: Option<Instance>,
}

impl PartialEq for ArmedScrollChrome {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.spec == other.spec
            && self.outer_origin == other.outer_origin
            && self.pinh_dxy == other.pinh_dxy
            && self.pinh_rigid == other.pinh_rigid
            && self.hit_clip_pt == other.hit_clip_pt
            && self.dpi_scale == other.dpi_scale
            && self.arm_logical_scroll_y == other.arm_logical_scroll_y
            && self.arm_base_scroll_y == other.arm_base_scroll_y
            && self.overlay == other.overlay
            && self.track_node == other.track_node
            && self.slot_node == other.slot_node
            && self.thumb_node == other.thumb_node
            && self.press_node == other.press_node
            && self.base_thumb_slot == other.base_thumb_slot
            && opt_instance_bytes_eq(&self.thumb_template, &other.thumb_template)
    }
}

/// Pure same-frame evaluation output for an [`ArmedScrollChrome`] at a logical vertical scroll offset.
#[derive(Clone, Copy, Debug)]
pub struct EvaluatedScrollChrome {
    pub logical_scroll_y: f32,
    pub shows: bool,
    pub track_local_rect: [f32; 4],
    pub slot_local_rect: [f32; 4],
    pub thumb_local_rect: [f32; 4],
    pub slot_drawn_xywh_pt: [f32; 4],
    pub thumb_drawn_xywh_pt: [f32; 4],
    pub press_drawn_xywh_pt: [f32; 4],
    pub press_hit_rect_pt: [f32; 4],
    pub thumb_instance: Option<Instance>,
}

impl PartialEq for EvaluatedScrollChrome {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.logical_scroll_y == other.logical_scroll_y
            && self.shows == other.shows
            && self.track_local_rect == other.track_local_rect
            && self.slot_local_rect == other.slot_local_rect
            && self.thumb_local_rect == other.thumb_local_rect
            && self.slot_drawn_xywh_pt == other.slot_drawn_xywh_pt
            && self.thumb_drawn_xywh_pt == other.thumb_drawn_xywh_pt
            && self.press_drawn_xywh_pt == other.press_drawn_xywh_pt
            && self.press_hit_rect_pt == other.press_hit_rect_pt
            && opt_instance_bytes_eq(&self.thumb_instance, &other.thumb_instance)
    }
}

impl ArmedScrollChrome {
    /// Maps a `LayerSample::scroll_offset.y` value back to the exact logical vertical scroll
    /// offset (`ScrollPos.offset[1]`), preserving exact sub-quantum arm offsets when unmoved.
    #[inline]
    pub fn logical_scroll_y_for_sample(&self, sample_scroll_y: f32) -> f32 {
        if self.arm_base_scroll_y.is_finite()
            && self.arm_logical_scroll_y.is_finite()
            && (sample_scroll_y - self.arm_base_scroll_y).abs() <= 1e-4
        {
            self.arm_logical_scroll_y
        } else {
            sample_scroll_y
        }
    }

    #[inline]
    fn spec_is_finite(&self) -> bool {
        let sp = &self.spec;
        sp.viewport_size[0].is_finite()
            && sp.viewport_size[0] >= 0.0
            && sp.viewport_size[1].is_finite()
            && sp.viewport_size[1] >= 0.0
            && sp.device_pixels.is_finite()
            && sp.device_pixels >= 0.0
            && [
                sp.max_scroll[0],
                sp.max_scroll[1],
                sp.strip_width,
                sp.thumb_width,
                sp.widest_width,
                sp.edge_gap,
                sp.top_offset,
                sp.end_offset,
                sp.inset,
                sp.min_thumb,
                sp.clear_border,
                self.pinh_dxy[0],
                self.pinh_dxy[1],
                self.pinh_rigid[0],
                self.pinh_rigid[1],
                self.hit_clip_pt[0],
                self.hit_clip_pt[1],
                self.hit_clip_pt[2],
                self.hit_clip_pt[3],
            ]
            .into_iter()
            .all(f32::is_finite)
    }

    /// Maps [`Self::base_thumb_slot`] (in `PresentBridge::base_instances`) into the concatenated
    /// `[prefix, retained, suffix]` GPU buffer layout.
    #[inline]
    pub fn gpu_thumb_slot(&self, prefix_end: u32, retained_len: u32) -> Option<u32> {
        let base = self.base_thumb_slot?;
        if base < prefix_end {
            Some(base)
        } else {
            base.checked_add(retained_len)
        }
    }

    /// Evaluates canonical native vertical scrollbar geometry, hit rect, drawn boxes, and 128-byte
    /// device-pixel thumb `Instance` at `logical_scroll_y`, returning `None` fail-closed if inputs
    /// are non-finite, out of scroll bounds, or would flip overflow visibility.
    pub fn evaluate(&self, logical_scroll_y: f32) -> Option<EvaluatedScrollChrome> {
        if !logical_scroll_y.is_finite()
            || !self.dpi_scale.is_finite()
            || self.dpi_scale <= 0.0
            || !self.outer_origin[0].is_finite()
            || !self.outer_origin[1].is_finite()
            || !self.spec_is_finite()
        {
            return None;
        }
        let s = sanitize_scale(self.dpi_scale);
        let sp = &self.spec;
        let max_y = sp.max_scroll[1].max(0.0);
        if logical_scroll_y < -1e-2 || logical_scroll_y > max_y + 1e-2 {
            return None;
        }
        let clamped_y = logical_scroll_y.clamp(0.0, max_y);
        let len = sp.viewport_size[1] - sp.top_offset - 2.0 * sp.inset;
        let shows = max_y > 0.5 && len >= sp.min_thumb;
        if shows != self.base_thumb_slot.is_some() || shows != self.thumb_template.is_some() {
            return None;
        }

        let (raw_top, raw_len) = compute_vertical_thumb(sp, max_y, clamped_y, len.max(0.0));
        let top = raw_top + sp.clear_border;
        let h = if shows {
            (raw_len - 2.0 * sp.clear_border).max(0.0)
        } else {
            0.0
        };

        let flowed = |[x, y, w, bh]: [f32; 4], within: f32| {
            [if sp.rtl { within - x - w } else { x }, y, w, bh]
        };
        let (sw, ww, tw) = (sp.strip_width, sp.widest_width, sp.thumb_width);
        let strip_len = if shows { len } else { 0.0 };
        let across = sp.viewport_size[0] - sp.end_offset;
        let from = across - if sp.gutter { 0.0 } else { sw };
        let track_local_rect = flowed(
            [from, sp.top_offset + sp.inset, sw, strip_len],
            sp.viewport_size[0],
        );

        let (slot_start, slot_w) = if sp.thumb_only {
            (0.0, sw)
        } else if sp.centered {
            ((sw - ww) * 0.5, ww)
        } else {
            (sw - sp.edge_gap - ww, ww)
        };
        let slot_local_rect = flowed([slot_start, top, slot_w, h], sw);

        let (thumb_within, thumb_across) = if sp.thumb_only {
            (sw, sw - sp.edge_gap - tw)
        } else if sp.centered {
            (ww, (ww - tw) * 0.5)
        } else {
            (ww, ww - tw)
        };
        let thumb_local_rect = flowed([thumb_across, 0.0, tw, h], thumb_within);

        let at = |o: [f64; 2], r: [f32; 4]| [o[0] + f64::from(r[0]), o[1] + f64::from(r[1])];
        let track_o = at(self.outer_origin, track_local_rect);
        let slot_o = at(track_o, slot_local_rect);
        let thumb_o = at(slot_o, thumb_local_rect);
        let snap = |o: [f64; 2], r: [f32; 4]| {
            snap_chrome_box(o[0], o[1], r[2], r[3], self.pinh_dxy, self.pinh_rigid, s)
        };
        let (_, slot_drawn_xywh_pt, slot_rect_pt) = snap(slot_o, slot_local_rect);
        let (thumb_inst_rect_px, thumb_drawn_xywh_pt, _) = snap(thumb_o, thumb_local_rect);
        let (press_drawn_xywh_pt, press_raw_pt) = if sp.thumb_only {
            (slot_drawn_xywh_pt, slot_rect_pt)
        } else {
            let (_, track_drawn, track_pt) = snap(track_o, track_local_rect);
            (track_drawn, track_pt)
        };
        let press_hit_rect_pt = [
            press_raw_pt[0].max(self.hit_clip_pt[0]),
            press_raw_pt[1].max(self.hit_clip_pt[1]),
            press_raw_pt[2].min(self.hit_clip_pt[2]),
            press_raw_pt[3].min(self.hit_clip_pt[3]),
        ];

        let thumb_instance = if let Some(mut inst) = self.thumb_template {
            if inst.kind() != Some(Kind::Rect)
                || inst.fade != [0; 4]
                || !thumb_inst_rect_px.into_iter().all(f32::is_finite)
                || !(thumb_inst_rect_px[2] > 0.0 && thumb_inst_rect_px[3] > 0.0)
            {
                return None;
            }
            inst.rect = thumb_inst_rect_px;
            Some(inst)
        } else {
            None
        };

        if [
            track_local_rect,
            slot_local_rect,
            thumb_local_rect,
            slot_drawn_xywh_pt,
            thumb_drawn_xywh_pt,
            press_drawn_xywh_pt,
            press_hit_rect_pt,
        ]
        .into_iter()
        .flatten()
        .any(|v| !v.is_finite())
        {
            return None;
        }

        Some(EvaluatedScrollChrome {
            logical_scroll_y: clamped_y,
            shows,
            track_local_rect,
            slot_local_rect,
            thumb_local_rect,
            slot_drawn_xywh_pt,
            thumb_drawn_xywh_pt,
            press_drawn_xywh_pt,
            press_hit_rect_pt,
            thumb_instance,
        })
    }

    /// Evaluates canonical native vertical scrollbar geometry and applies `opacity` directly from
    /// unscaled premultiplied `base_fill` (zero division ULP drift).
    pub fn evaluate_with_opacity(
        &self,
        logical_scroll_y: f32,
        base_fill: [f32; 4],
        opacity: f32,
    ) -> Option<EvaluatedScrollChrome> {
        let mut eval = self.evaluate(logical_scroll_y)?;
        if let Some(inst) = eval.thumb_instance {
            eval.thumb_instance = Some(scale_thumb_instance_opacity(inst, base_fill, opacity)?);
        }
        Some(eval)
    }

    /// Like [`Self::build_pose_quads`], applying `opacity` directly from unscaled premultiplied
    /// `base_fill` onto the emitted thumb quad.
    pub fn build_pose_quads_with_opacity(
        &self,
        prefix_end: u32,
        retained_len: u32,
        total_instances: u32,
        sample_scroll_y: f32,
        base_fill: [f32; 4],
        opacity: f32,
    ) -> Result<
        (
            [PoseChromeQuad; POSE_MAX_CHROME_QUADS],
            u8,
            EvaluatedScrollChrome,
        ),
        PoseRejectReason,
    > {
        let (mut quads, count, mut eval) =
            self.build_pose_quads(prefix_end, retained_len, total_instances, sample_scroll_y)?;
        if count > 0 {
            if !quads[0].set_opacity_with_base(base_fill, opacity) {
                return Err(PoseRejectReason::UnsupportedSubtree);
            }
            eval.thumb_instance = Some(quads[0].instance);
        }
        Ok((quads, count, eval))
    }

    /// Evaluates and validates the bounded GPU [`PoseChromeQuad`] array for `sample_scroll_y`
    /// against `(prefix_end, retained_len, total_instances)`.
    pub fn build_pose_quads(
        &self,
        prefix_end: u32,
        retained_len: u32,
        total_instances: u32,
        sample_scroll_y: f32,
    ) -> Result<
        (
            [PoseChromeQuad; POSE_MAX_CHROME_QUADS],
            u8,
            EvaluatedScrollChrome,
        ),
        PoseRejectReason,
    > {
        let logical_y = self.logical_scroll_y_for_sample(sample_scroll_y);
        let Some(eval) = self.evaluate(logical_y) else {
            return Err(PoseRejectReason::UnsupportedSubtree);
        };
        let mut quads = [PoseChromeQuad::default(); POSE_MAX_CHROME_QUADS];
        let count = if let Some(instance) = eval.thumb_instance {
            let Some(gpu_slot) = self.gpu_thumb_slot(prefix_end, retained_len) else {
                return Err(PoseRejectReason::UnsupportedSubtree);
            };
            let retained_end = prefix_end.saturating_add(retained_len);
            if gpu_slot >= total_instances || (gpu_slot >= prefix_end && gpu_slot < retained_end) {
                return Err(PoseRejectReason::UnsupportedSubtree);
            }
            let base_fill = if instance.params[3] == 1.0 {
                instance.fill
            } else {
                [0.0; 4]
            };
            quads[0] = PoseChromeQuad {
                slot: gpu_slot,
                instance,
                base_fill,
            };
            1u8
        } else {
            0u8
        };
        Ok((quads, count, eval))
    }

    /// Converts `eval.press_hit_rect_pt` into a non-empty [`PresentRect`], if visible.
    #[inline]
    pub fn press_present_rect(eval: &EvaluatedScrollChrome) -> Option<PresentRect> {
        let [x0, y0, x1, y1] = eval.press_hit_rect_pt;
        (x1 > x0 && y1 > y0).then(|| PresentRect::from_edges(x0, y0, x1, y1))
    }
}

/// Canonical vertical thumb `(offset, length)` matching `rune_headless::scroll_bar::thumb_geometry`
/// (including Chromium `device_pixels` rounding/truncation and sub-pixel non-zero nudge).
#[inline]
fn compute_vertical_thumb(
    spec: &VerticalNativeChromeSpec,
    max: f32,
    offset: f32,
    track_len: f32,
) -> (f32, f32) {
    let (shown, min_thumb, dp) = (spec.viewport_size[1], spec.min_thumb, spec.device_pixels);
    if dp > 0.0 {
        let track = (track_len * dp).round();
        let len = (track * shown / (shown + max).max(1.0))
            .round()
            .max((min_thumb * dp).round())
            .min(track);
        let pos = if max > 0.0 {
            (track - len) * (offset / max).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let pos = if pos > 0.0 && pos < 1.0 {
            1.0
        } else {
            pos.trunc()
        };
        return (pos / dp, len / dp);
    }
    let len = (track_len * shown / (shown + max).max(1.0))
        .max(min_thumb)
        .min(track_len);
    let top = if max > 0.0 {
        (track_len - len) * (offset / max).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (top, len)
}

/// Replicates `Scene::compute` (`snap_rect`) + `RuntimeCore::build` (`grid` + `pixel_snap::snap`)
/// at rest for an unscaled, unturned, non-scrolled chrome box.
#[inline]
fn snap_chrome_box(
    ox: f64,
    oy: f64,
    w: f32,
    h: f32,
    pinh_dxy: [f32; 2],
    pinh_rigid: [f32; 2],
    s: f32,
) -> ([f32; 4], [f32; 4], [f32; 4]) {
    let shown = Rect::new(ox as f32, oy as f32, w.max(0.0), h.max(0.0));
    let p_rect = rune_motion::snap::snap_rect(shown, s);
    let raw = p_rect.edges();
    let rect_pt: [f32; 4] = std::array::from_fn(|i| raw[i] + pinh_dxy[i % 2]);
    let r_exact = rect_pt.map(|v| rune_motion::snap::grid(v, s) * s);
    let quantize_px = |v: f32| {
        if v.abs() < 131_072.0 {
            (v * 64.0).round() / 64.0 + 0.0
        } else {
            v
        }
    };
    let rigid = pinh_rigid.map(|v| quantize_px(v * s));
    let grid64 = |v: f32| (v * 64.0).round() / 64.0;
    let round_half_up = |v: f32| (v + 0.5).floor();
    let mut r_px = r_exact;
    for axis in 0..2 {
        let (a, b) = (axis, axis + 2);
        let rest_a = grid64(r_exact[a] - rigid[axis]);
        let rest_b = grid64(r_exact[b] - rigid[axis]);
        if rest_b - rest_a >= 0.5 {
            let shift = round_half_up(rigid[axis]);
            let lo = round_half_up(rest_a);
            let hi = round_half_up(rest_b).max(lo + 1.0);
            r_px[a] = lo + shift;
            r_px[b] = hi + shift;
        }
    }
    let screen_r = [
        r_exact[0],
        r_exact[1],
        r_exact[2].max(r_exact[0]),
        r_exact[3].max(r_exact[1]),
    ];
    let drawn_xywh_pt = [
        screen_r[0] / s,
        screen_r[1] / s,
        (screen_r[2] - screen_r[0]) / s,
        (screen_r[3] - screen_r[1]) / s,
    ];
    let inst_rect_px = [
        r_px[0],
        r_px[1],
        (r_px[2] - r_px[0]).max(0.0),
        (r_px[3] - r_px[1]).max(0.0),
    ];
    (inst_rect_px, drawn_xywh_pt, rect_pt)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_rect_inst(fill: [f32; 4], opacity: f32) -> Instance {
        let mut inst = Instance::zeroed();
        inst.rect = [194.0, 12.0, 4.0, 40.0];
        inst.fill = fill.map(|v| v * opacity);
        inst.params = [0.0, rune_paint::KIND_RECT, 0.0, opacity];
        inst
    }

    #[test]
    fn pose_chrome_quad_scales_premultiplied_fill_bit_exact_without_division_ulp_drift() {
        // Alpha 0.9 armed at 0.3 and restored to 1.0: dividing rounded `0.9 * 0.3` by `0.3` drifts
        // by 1 ULP (`0.900000036` vs `0.900000000`), whereas multiplying stored `base_fill` is
        // bit-exact with normal paint + `Instance::scale_opacity`.
        let base_fill = [0.62 * 0.9, 0.72 * 0.9, 0.86 * 0.9, 0.9];
        let armed_at_03 = sample_rect_inst(base_fill, 0.3);
        let quad = PoseChromeQuad::from_base_fill(12, armed_at_03, base_fill);

        // Arm opacity 0.3 matches direct `Instance::scale_opacity(0.3)` bit-for-bit.
        let mut expected_03 = sample_rect_inst(base_fill, 1.0);
        expected_03.scale_opacity(0.3);
        let at_03 = quad.with_opacity(0.3).expect("at 0.3");
        assert_eq!(bytemuck::bytes_of(&at_03.instance), bytemuck::bytes_of(&expected_03));

        // Mid-fade 0.65 matches direct `Instance::scale_opacity(0.65)` bit-for-bit.
        let mut expected_65 = sample_rect_inst(base_fill, 1.0);
        expected_65.scale_opacity(0.65);
        let at_65 = quad.with_opacity(0.65).expect("at 0.65");
        assert_eq!(bytemuck::bytes_of(&at_65.instance), bytemuck::bytes_of(&expected_65));

        // Restoring from 0.3 to 1.0 recovers `base_fill` BIT-EXACT (zero ULP drift on alpha 0.9!).
        let restored = quad.with_opacity(1.0).expect("restored to 1.0");
        assert_eq!(restored.instance.params[3].to_bits(), 1.0f32.to_bits());
        for k in 0..4 {
            assert_eq!(
                restored.instance.fill[k].to_bits(),
                base_fill[k].to_bits(),
                "channel {k} must match base_fill bit-for-bit without division drift"
            );
        }

        // Opacity at or below paint cutoff zeroes premul fill and params[3].
        let hidden = quad.with_opacity(0.0).expect("scale to 0.0");
        assert_eq!(hidden.instance.fill, [0.0; 4]);
        assert_eq!(hidden.instance.params[3], 0.0);

        // Non-finite opacity or missing `base_fill` fails closed.
        assert!(quad.with_opacity(f32::NAN).is_none());
        let no_base = PoseChromeQuad::from_base_fill(12, armed_at_03, [0.0; 4]);
        assert!(no_base.with_opacity(0.5).is_none());
    }
}
