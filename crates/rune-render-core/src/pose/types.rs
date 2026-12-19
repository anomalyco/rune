//! Armed GPU layout, staged op and GPU state types of the pose-only draw path.

use rune_present::{
    LayerContentKey, POSE_MAX_CHROME_QUADS, POSE_MAX_FADE_QUADS, PosePlan, PoseSubmit,
    RetainedLayerId,
};
use rune_paint::atlas::GlyphAtlas;

use crate::{ElementShaderDraw, Instance, LayerDropShadowDraw, LayerMaskDraw, LayerMotionBlurDraw};

/// Immutable GPU layout metadata describing the currently armed `[prefix, retained, suffix]`
/// stream resident inside `Renderer::instances`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArmedGpuLayout {
    pub layer_id: RetainedLayerId,
    pub content_key: LayerContentKey,
    pub prefix_end: u32,
    pub retained_start: u32,
    pub retained_end: u32,
    pub fade_count: u8,
    pub total_instances: u32,
    pub viewport: (u32, u32),
    pub format: rune_gpu::TextureFormat,
    pub srgb_blend: bool,
    pub atlas_epoch: u64,
    pub binding_epoch: u64,
    pub base_stream_rev: u64,
}

/// One-shot pose operation staged by `prepare_window_render` and consumed once by `draw_ui` /
/// `Frame::draw_ui`.
#[derive(Clone, Copy, Debug)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub enum StagedPoseOp {
    /// Bypass `prepare_ui` / rebatching and draw from the already-armed GPU buffer with a 16 B
    /// projection uniform write + hardware scissor.
    PoseOnly(PosePlan),
    /// Upload `[prefix, raw_retained_instances, suffix]` once on this commit frame, arm
    /// [`PoseGpuState`], and draw through the pose projection + hardware scissor.
    ArmAndDraw {
        plan: PosePlan,
        base_stream_rev: u64,
    },
}

/// Borrowed frame inputs for arming and drawing one retained pose layer on [`Renderer`](crate::Renderer) without
/// copying the instance stream.
pub struct PoseArmInput<'a> {
    pub atlas: &'a mut dyn GlyphAtlas,
    pub prefix: &'a [Instance],
    pub retained: &'a [Instance],
    pub suffix: &'a [Instance],
    pub fade_stops: [f32; 2],
    pub element_shaders: &'a [ElementShaderDraw],
    pub layer_masks: &'a [LayerMaskDraw],
    pub layer_motion_blurs: &'a [LayerMotionBlurDraw],
    pub layer_drop_shadows: &'a [LayerDropShadowDraw],
    pub viewport: (u32, u32),
    pub plan: PosePlan,
    pub base_stream_rev: u64,
}

/// GPU atlas and binding epochs of the newly armed pose layout returned after
/// [`Renderer::arm_and_draw_pose`](crate::Renderer::arm_and_draw_pose) succeeds so the caller commits the presenter arm strictly after
/// drawing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArmedPoseDraw {
    pub atlas_epoch: u64,
    pub binding_epoch: u64,
}

/// Lazily allocated GPU resources for one armed retained pose layer on [`Renderer`](crate::Renderer).
pub struct PoseGpuState {
    pub projection_buf: rune_staging::OwnedBuffer,
    pub base_bind: rune_gpu::BindGroup,
    pub image_binds: Vec<Option<rune_gpu::BindGroup>>,
    pub glyph_binds: Vec<Option<rune_gpu::BindGroup>>,
    pub armed: Option<ArmedGpuLayout>,
    /// True once any stationary prefix/suffix layer targets for `armed` have been encoded into the
    /// active command encoder (immediately `true` when `layers.plan_is_empty()`).
    pub targets_encoded: bool,
    pub staged: Option<StagedPoseOp>,
    pub chrome_resident: [Option<(u32, Instance)>; POSE_MAX_CHROME_QUADS],
    pub fade_resident: [Option<Instance>; POSE_MAX_FADE_QUADS],
    pub last_submit: Option<PoseSubmit>,
    pub pose_16b_writes: u64,
    pub pose_chrome_quad_writes: u64,
    pub pose_chrome_bytes: u64,
    pub pose_draws: u64,
}

impl PoseGpuState {
    #[inline]
    pub fn buffer_bytes(&self) -> u64 {
        self.projection_buf.size()
    }

    #[inline]
    pub fn is_armed(&self) -> bool {
        self.armed.is_some()
    }
}


#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PoseBindMode {
    Normal,
    RetainedPose,
}
