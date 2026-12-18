use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::Staging;
use crate::tests::gpu;

#[test]
fn submit_and_auto_submit_release_inner_lock_before_queue_submit() {
    let Some((device, queue)) = gpu() else { return };
    let staging = Staging::new(&device, &queue);
    let dst = device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("reentrant staging dst"),
        size: 64,
        usage: rune_gpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    let ran = Arc::new(AtomicBool::new(false));
    let ran_cb = Arc::clone(&ran);
    let st_cb = staging.clone();
    let dst_cb = dst.clone();
    let enc = device.create_command_encoder(&Default::default());
    enc.on_submitted_work_done(move || {
        let stats = st_cb.stats();
        assert!(stats.submits <= 64);
        st_cb.write_buffer(&dst_cb, 0, &[9u8; 4]);
        st_cb.trim();
        ran_cb.store(true, Ordering::Release);
    });
    queue.submit([enc.finish()]);

    for _ in 0..10 {
        if ran.load(Ordering::Acquire) {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
        staging.write_buffer(&dst, 0, &[7u8; 64]);
        staging.submit();
    }
    device
        .poll(rune_gpu::PollType::wait_indefinitely())
        .expect("drain reentrant callback");
    assert!(ran.load(Ordering::Acquire));
}
