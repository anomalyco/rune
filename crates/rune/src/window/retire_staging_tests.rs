use std::sync::Arc;
use std::time::Duration;

use rune_gpu::{Backend, PollStatus, PollType};

use super::{Retire, VisibleRestPoll, has_staging_in_flight_above_idle, should_poll_trim_unused};
use crate::render::residency::ResidencyDetail;
use crate::render::{Gpu, OFFSCREEN_FORMAT, Renderer};
use crate::runtime::{Env, Runtime};
use crate::{Cx, El};

#[test]
fn should_poll_trim_unused_polls_when_staging_in_flight_exceeds_idle_floor() {
    for backend in [Backend::Dx12, Backend::Vulkan, Backend::Metal, Backend::Gl] {
        assert!(should_poll_trim_unused(
            false, false, false, true, backend, 0, false, false,
        ));
        assert!(!should_poll_trim_unused(
            true, false, false, true, backend, 0, false, false,
        ));
    }
    for backend in [Backend::Dx12, Backend::Vulkan, Backend::Gl] {
        assert!(!should_poll_trim_unused(
            false, false, false, false, backend, 0, false, false,
        ));
    }
}

#[test]
fn run_visible_rest_poll_requests_trim_whenever_poll_runs() {
    let now = crate::time::now();
    for (plan, expected_polls) in [
        (VisibleRestPoll::None, 0u8),
        (VisibleRestPoll::ClearLost, 0u8),
        (VisibleRestPoll::PollOnce, 1u8),
        (VisibleRestPoll::RetireNow, 1u8),
    ] {
        let mut retire: Retire<()> = Retire::default();
        let mut polls = 0u8;
        let should_trim = retire.run_visible_rest_poll(
            plan,
            || (),
            now,
            |kind| {
                assert!(matches!(kind, PollType::Poll));
                polls += 1;
                Some(PollStatus::QueueEmpty)
            },
            |_| panic!("QueueEmpty must not arm deferred retry"),
        );
        assert_eq!((polls, should_trim), (expected_polls, expected_polls == 1));
    }
}

#[test]
fn give_back_with_drop_trims_normal_staging_chunks_returned_by_rest_poll() {
    fn empty_view(_: &(), _: &mut Cx<()>) -> El {
        crate::el()
    }
    if !Gpu::test_adapter_available() {
        return;
    }
    let gpu = Arc::new(
        Gpu::try_for_display(Gpu::wgpu_instance(), rune_gpu::Features::empty())
            .expect("display wgpu device"),
    );
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut rt = Runtime::new((), empty_view, (32.0, 32.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let dst = gpu.device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("retire-staging-dst"),
        size: 64,
        usage: rune_gpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let staging = renderer.core.uploads.staging(&gpu.device, &gpu.queue);
    assert_eq!(staging.in_flight_chunks(), 0);
    assert!(!has_staging_in_flight_above_idle(&renderer));

    staging.write_buffer(&dst, 0, &[1u8; 64]);
    if staging.stats().direct > 0 {
        // Direct in-place writers (e.g. Apple Silicon shared buffers) bypass staging chunks.
        return;
    }
    let mut encoders = Vec::new();
    let mut e1 = gpu.device.create_command_encoder(&Default::default());
    staging.flush(&mut e1);
    encoders.push(e1.finish());
    assert_eq!(staging.in_flight_chunks(), 1);
    assert!(!has_staging_in_flight_above_idle(&renderer));

    for byte in [2u8, 3u8] {
        staging.write_buffer(&dst, 0, &[byte; 64]);
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        staging.flush(&mut enc);
        encoders.push(enc.finish());
    }
    assert_eq!(staging.in_flight_chunks(), 3);
    assert!(!staging.has_oversized_in_flight());
    assert!(has_staging_in_flight_above_idle(&renderer));

    gpu.queue.submit(encoders);

    // Drive retirement solely through `give_back_with_drop(false)` so the chunks are returned by
    // the visible rest poll itself, asserting the post-poll trim on every turn until drained.
    let mut retire = Retire::default();
    let wait_start = crate::time::now();
    loop {
        retire.give_back_with_drop(
            &gpu,
            &mut renderer,
            rt.core_mut(),
            false,
            crate::time::now(),
            ResidencyDetail::Owners,
            true,
        );
        let res = staging.residency();
        assert!(
            res.evictable_bytes <= (rune_staging::IDLE_KEEP_CHUNKS as u64) * 128 * 1024,
            "rest poll must trim returned <=128 KiB chunks immediately: {res:?}",
        );
        if staging.in_flight_chunks() == 0 {
            assert!(
                res.allocations <= rune_staging::IDLE_KEEP_CHUNKS as u32,
                "rest poll must trim all returned <=128 KiB chunks to IDLE_KEEP_CHUNKS: {res:?}",
            );
            break;
        }
        assert!(
            wait_start.elapsed() < Duration::from_secs(5),
            "in-flight staging chunks did not retire within 5s: {res:?}",
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(!has_staging_in_flight_above_idle(&renderer));
}
