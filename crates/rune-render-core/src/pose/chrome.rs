//! Validation and bounded 128-byte GPU instance buffer patching for certified scroll-chrome
//! quads during `PoseOnly` rendering.

#![forbid(unsafe_code)]

use rune_paint::{Instance, Kind};
use rune_present::{POSE_MAX_CHROME_QUADS, PoseChromeQuad, PosePlan};

use crate::Renderer;
use crate::draw::RunKind;

/// Whether `inst` is an unfaded `Kind::Rect` instance.
fn is_plain_rect(inst: &Instance) -> bool {
    inst.kind() == Some(Kind::Rect) && inst.fade == [0; 4]
}

/// `plan.chrome_quads()` when each one patches a plain rect at its own in-bounds slot outside the
/// posed retained range.
fn checked_quads(plan: &PosePlan) -> Option<&[PoseChromeQuad]> {
    if plan.chrome_count as usize > POSE_MAX_CHROME_QUADS {
        return None;
    }
    let quads = plan.chrome_quads();
    let ok = quads.iter().enumerate().all(|(idx, q)| {
        q.slot < plan.total_instances
            && !(plan.retained_start..plan.fade_end()).contains(&q.slot)
            && is_plain_rect(&q.instance)
            && quads[..idx].iter().all(|prev| prev.slot != q.slot)
    });
    ok.then_some(quads)
}

/// Validates `plan.chrome_quads()` against the freshly concatenated `[prefix, retained, suffix]`
/// stream at arm time and snapshots the initial GPU-resident instance at each chrome slot.
pub(super) fn validate_arm_chrome_quads(
    plan: &PosePlan,
    all: &[Instance],
) -> Option<[Option<(u32, Instance)>; POSE_MAX_CHROME_QUADS]> {
    let mut resident = [None; POSE_MAX_CHROME_QUADS];
    for (idx, q) in checked_quads(plan)?.iter().enumerate() {
        let initial = all.get(q.slot as usize).filter(|i| is_plain_rect(i))?;
        resident[idx] = Some((q.slot, *initial));
    }
    Some(resident)
}

/// Validates `plan.chrome_quads()` against the armed renderer's `kinds` table before encoding a
/// `PoseOnly` draw.
pub(super) fn validate_live_chrome_quads(plan: &PosePlan, kinds: &[RunKind]) -> bool {
    let rect = |k: &RunKind| k.is_rect();
    checked_quads(plan).is_some_and(|quads| {
        quads
            .iter()
            .all(|q| kinds.get(q.slot as usize).is_some_and(rect))
    })
}

impl Renderer {
    /// Writes only the chrome `Instance` slots whose 128-byte representation changed relative to
    /// what is currently resident in `self.instances`, ahead of opening the `PoseOnly` render pass.
    pub(super) fn apply_pose_chrome_writes(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        encoder: &mut rune_gpu::CommandEncoder,
        plan: &PosePlan,
    ) -> u32 {
        let mut written = 0u32;
        for (idx, q) in plan.chrome_quads().iter().enumerate() {
            let bytes = bytemuck::bytes_of(&q.instance);
            let resident = self.pose.as_deref().and_then(|p| p.chrome_resident[idx]);
            if resident.is_some_and(|(s, cur)| s == q.slot && bytemuck::bytes_of(&cur) == bytes) {
                continue;
            }
            let inst_buf = self.instances.buffer().clone();
            let byte_offset = (q.slot as usize * core::mem::size_of::<Instance>()) as u64;
            self.write_buffer(device, queue, encoder, &inst_buf, byte_offset, bytes);
            if let Some(kind_slot) = self.kinds.get_mut(q.slot as usize) {
                *kind_slot = RunKind::of(&q.instance);
            }
            if let Some(pose) = self.pose.as_deref_mut() {
                pose.chrome_resident[idx] = Some((q.slot, q.instance));
            }
            written = written.saturating_add(1);
        }
        written
    }

    /// Writes only the stationary fade-scrim `Instance` slots at `retained_end..fade_end()` whose
    /// 128-byte representation changed relative to `PoseGpuState::fade_resident`, keeping interior
    /// frames at `0` uploaded bytes and updating `self.kinds[slot]` on ramp transitions.
    pub(super) fn apply_pose_fade_writes(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        encoder: &mut rune_gpu::CommandEncoder,
        plan: &PosePlan,
    ) -> u32 {
        let mut written = 0u32;
        for (idx, inst) in plan.fade_quads().iter().enumerate() {
            let bytes = bytemuck::bytes_of(inst);
            let resident = self.pose.as_deref().and_then(|p| p.fade_resident[idx]);
            if resident.is_some_and(|cur| bytemuck::bytes_of(&cur) == bytes) {
                continue;
            }
            let slot = plan.retained_end.saturating_add(idx as u32);
            let inst_buf = self.instances.buffer().clone();
            let byte_offset = (slot as usize * core::mem::size_of::<Instance>()) as u64;
            self.write_buffer(device, queue, encoder, &inst_buf, byte_offset, bytes);
            if let Some(kind_slot) = self.kinds.get_mut(slot as usize) {
                *kind_slot = RunKind::of(inst);
            }
            if let Some(pose) = self.pose.as_deref_mut() {
                pose.fade_resident[idx] = Some(*inst);
            }
            written = written.saturating_add(1);
        }
        written
    }
}

/// Whether `inst` is a finite, borderless, unfeathered, non-slanted `Kind::Rect` suitable for a
/// stationary fade-scrim slot (including `Instance::zeroed()` for inactive edges).
pub(super) fn is_valid_fade_rect(inst: &Instance) -> bool {
    inst.kind() == Some(Kind::Rect)
        && inst.rect.iter().all(|v| v.is_finite())
        && inst.radii.iter().all(|v| v.is_finite())
        && inst.fill.iter().all(|v| v.is_finite())
        && inst.border.iter().all(|v| v.is_finite())
        && inst.params.iter().all(|v| v.is_finite())
        && inst.uv.iter().all(|v| v.is_finite())
        && inst.clip.iter().all(|v| v.is_finite())
        && inst.params[0] == 0.0
        && inst.params[2] == 0.0
        && inst.uv == [0.0; 4]
}

/// Returns `true` when every evaluated fade scrim in `quads` passes [`is_valid_fade_rect`].
pub(super) fn validate_fade_quad_instances(quads: &[Instance]) -> bool {
    quads.iter().all(is_valid_fade_rect)
}

/// Validates `plan.fade_quads()` against the armed renderer's `kinds` table before encoding a
/// `PoseOnly` draw.
pub(super) fn validate_live_fade_quads(plan: &PosePlan, kinds: &[RunKind]) -> bool {
    plan.fade_quads().iter().enumerate().all(|(idx, inst)| {
        let slot = plan.retained_end.saturating_add(idx as u32) as usize;
        is_valid_fade_rect(inst) && kinds.get(slot).is_some_and(|k| k.is_rect())
    })
}
