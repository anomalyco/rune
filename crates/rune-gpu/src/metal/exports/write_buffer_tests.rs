use core::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::metal::exports;
use crate::types::{
    BufferDescriptor, BufferUsages, CommandEncoderDescriptor, DeviceDescriptor, ErrorFilter,
    InstanceDescriptor, MapMode, PollType, RequestAdapterOptions,
};

fn open_metal() -> Option<(exports::Device, exports::Queue)> {
    let instance = exports::Instance::new(InstanceDescriptor::new_without_display_handle());
    let adapter =
        rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions::default()))
            .ok()?;
    rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default())).ok()
}

fn read_buf(device: &exports::Device, queue: &exports::Queue, src: &exports::Buffer) -> Vec<u8> {
    let rb = device.create_buffer(&BufferDescriptor {
        label: Some("wb_test_rb"),
        size: src.size(),
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    enc.copy_buffer_to_buffer(src, 0, &rb, 0, Some(src.size()));
    let ok = Arc::new(AtomicBool::new(false));
    let ok2 = Arc::clone(&ok);
    enc.map_buffer_on_submit(&rb, MapMode::Read, .., move |res| {
        ok2.store(res.is_ok(), Ordering::Release);
    });
    assert_ne!(queue.submit([enc.finish()]).index, 0);
    assert!(device.poll(PollType::wait_indefinitely()).is_ok());
    assert!(ok.load(Ordering::Acquire));
    let bytes = rb.slice(..).get_mapped_range().expect("readback map").to_vec();
    rb.unmap();
    bytes
}

#[test]
fn write_buffer_rejects_cross_device_buffer_without_mutating_target() {
    let Some((dev_a, q_a)) = open_metal() else { return };
    let Some((dev_b, q_b)) = open_metal() else { return };

    let buf_b = dev_b.create_buffer(&BufferDescriptor {
        label: Some("wb_cross_dev_b"),
        size: 16,
        usage: BufferUsages::COPY_DST | BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    q_b.write_buffer(&buf_b, 0, &[0x2A; 16]);

    let scope = dev_a.push_error_scope(ErrorFilter::Validation);
    q_a.write_buffer(&buf_b, 0, &[0x99; 16]);
    let err = rune_core::task::block_on(scope.pop()).expect("expected cross-device validation error");
    assert!(format!("{err}").contains("does not belong"), "unexpected: {err}");
    assert!(!dev_a.is_lost());
    assert_eq!(read_buf(&dev_b, &q_b, &buf_b), [0x2A; 16]);

    drop((dev_b, q_b));
    let scope_dropped = dev_a.push_error_scope(ErrorFilter::Validation);
    q_a.write_buffer(&buf_b, 0, &[0x88; 16]);
    assert!(rune_core::task::block_on(scope_dropped.pop()).is_some());
    assert!(!dev_a.is_lost());
}

#[test]
fn write_buffer_rejects_destroyed_buffer_without_mutating_contents() {
    let Some((device, queue)) = open_metal() else { return };

    for (label, usage) in [
        ("wb_destroyed_unmappable", BufferUsages::COPY_DST | BufferUsages::COPY_SRC),
        (
            "wb_destroyed_mappable",
            BufferUsages::MAP_READ | BufferUsages::COPY_DST | BufferUsages::COPY_SRC,
        ),
    ] {
        let buf = device.create_buffer(&BufferDescriptor {
            label: Some(label),
            size: 16,
            usage,
            mapped_at_creation: false,
        });
        queue.write_buffer(&buf, 0, &[0x22; 16]);
        buf.destroy();

        let scope = device.push_error_scope(ErrorFilter::Validation);
        queue.write_buffer(&buf, 0, &[0x77; 16]);
        let err = rune_core::task::block_on(scope.pop())
            .expect("expected destroyed-buffer validation error");
        assert!(format!("{err}").contains("destroyed"), "unexpected: {err}");

        queue.0.write_buffer_direct(&buf.raw, 0, &[0x88; 16]);
        #[cfg(not(feature = "test-gpu-noop"))]
        if let Some(direct) = crate::direct::try_direct() {
            assert!(!direct(&buf, 0, &[0x66; 16]));
        }
        assert_eq!(read_buf(&device, &queue, &buf), [0x22; 16]);
    }
}

#[test]
fn write_buffer_on_destroyed_device_is_silent_noop() {
    let Some((device, queue)) = open_metal() else { return };
    let mapped = device.create_buffer(&BufferDescriptor {
        label: Some("wb_destroyed_dev_mapped"),
        size: 16,
        usage: BufferUsages::COPY_DST,
        mapped_at_creation: true,
    });
    device.destroy();
    let scope = device.push_error_scope(ErrorFilter::Validation);
    queue.write_buffer(&mapped, 0, &[0x44; 16]);
    assert!(rune_core::task::block_on(scope.pop()).is_none());
    assert!(!device.is_lost());
    mapped.unmap();
}
