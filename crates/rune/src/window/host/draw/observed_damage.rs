//! Translate physical present rectangles to logical damage for frame observation.

use super::{Host, gpu_reports};

pub(in crate::window::host) use gpu_reports::{
    WindowGpuTelemetry, begin_gpu_frame_telemetry, deliver_post_frame_telemetry,
    finish_gpu_encode_telemetry, on_gpu_submit_aborted, release_gpu_timer_if_unobserved,
};

pub(in crate::window::host) fn on_gpu_frame_presented(
    host: &mut Host,
    present_rects: Option<&[[i32; 4]]>,
    whole_why: Option<&'static str>,
    size: (u32, u32),
) {
    // A renderer fallback that actually drew the whole frame still takes precedence.
    let damage = if whole_why.is_none()
        && present_rects.is_some()
        && host
            .win
            .as_ref()
            .is_some_and(|win| win.damage.synthetic_present)
    {
        Some([].as_slice())
    } else {
        present_rects
    };
    gpu_reports::on_gpu_frame_presented(host, damage, whole_why, size);
}
