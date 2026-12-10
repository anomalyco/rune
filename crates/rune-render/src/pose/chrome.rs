//! Validation and bounded 128-byte GPU instance buffer patching for certified scroll-chrome
//! quads during `PoseOnly` rendering.

#![forbid(unsafe_code)]

use rune_paint::{Instance, Kind};
use rune_present::{POSE_MAX_CHROME_QUADS, PosePlan};

use crate::Renderer;
use crate::draw::RunKind;

/// Validates `plan.chrome_quads()` against the freshly concatenated `[prefix, retained, suffix]`
/// stream at arm time and snapshots the initial GPU-resident instance at each chrome slot.
pub(super) fn validate_arm_chrome_quads(
    plan: &PosePlan,
    all: &[Instance],
) -> Option<[Option<(u32, Instance)>; POSE_MAX_CHROME_QUADS]> {
    let count = plan.chrome_count as usize;
    if count > POSE_MAX_CHROME_QUADS {
        return None;
    }
    let quads = plan.chrome_quads();
    let mut resident = [None; POSE_MAX_CHROME_QUADS];
    for (idx, q) in quads.iter().enumerate() {
        if q.slot >= plan.total_instances
            || (q.slot >= plan.retained_start && q.slot < plan.retained_end)
            || q.instance.kind() != Some(Kind::Rect)
            || q.instance.fade != [0; 4]
        {
            return None;
        }
        if quads[..idx].iter().any(|prev| prev.slot == q.slot) {
            return None;
        }
        let initial = *all.get(q.slot as usize)?;
        if initial.kind() != Some(Kind::Rect) || initial.fade != [0; 4] {
            return None;
        }
        resident[idx] = Some((q.slot, initial));
    }
    Some(resident)
}

/// Validates `plan.chrome_quads()` against the armed renderer's `kinds` table before encoding a
/// `PoseOnly` draw.
pub(super) fn validate_live_chrome_quads(plan: &PosePlan, kinds: &[RunKind]) -> bool {
    let count = plan.chrome_count as usize;
    if count > POSE_MAX_CHROME_QUADS {
        return false;
    }
    let quads = plan.chrome_quads();
    for (idx, q) in quads.iter().enumerate() {
        if q.slot >= plan.total_instances
            || (q.slot >= plan.retained_start && q.slot < plan.retained_end)
            || q.instance.kind() != Some(Kind::Rect)
            || q.instance.fade != [0; 4]
            || !matches!(
                kinds.get(q.slot as usize),
                Some(RunKind::Rect | RunKind::RectLarge)
            )
        {
            return false;
        }
        if quads[..idx].iter().any(|prev| prev.slot == q.slot) {
            return false;
        }
    }
    true
}

impl Renderer {
    /// Writes only the chrome `Instance` slots whose 128-byte representation changed relative to
    /// what is currently resident in `self.instances`, ahead of opening the `PoseOnly` render pass.
    pub(super) fn apply_pose_chrome_writes(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        plan: &PosePlan,
    ) -> u32 {
        let mut written = 0u32;
        for (idx, q) in plan.chrome_quads().iter().enumerate() {
            let same = self
                .pose
                .as_deref()
                .and_then(|p| p.chrome_resident[idx])
                .is_some_and(|(slot, cur)| {
                    slot == q.slot && bytemuck::bytes_of(&cur) == bytemuck::bytes_of(&q.instance)
                });
            if same {
                continue;
            }
            let inst_buf = self.instances.buffer().clone();
            let byte_offset = (q.slot as usize * core::mem::size_of::<Instance>()) as u64;
            self.write_buffer(
                device,
                queue,
                encoder,
                &inst_buf,
                byte_offset,
                bytemuck::bytes_of(&q.instance),
            );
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
}
