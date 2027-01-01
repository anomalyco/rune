use super::*;
use std::sync::Weak;

fn test_device() -> Option<rune_gpu::Device> {
    let mut noop = rune_gpu::InstanceDescriptor::new_without_display_handle();
    noop.backends = rune_gpu::Backends::NOOP;
    noop.backend_options.noop.enable = true;
    for desc in [noop, rune_gpu::InstanceDescriptor::new_without_display_handle()] {
        let instance = rune_gpu::Instance::new(desc);
        if let Ok(adapter) = rune_core::task::block_on(
            instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()),
        ) && let Ok((device, _queue)) = rune_core::task::block_on(
            adapter.request_device(&rune_gpu::DeviceDescriptor::default()),
        ) {
            return Some(device);
        }
    }
    None
}

fn make_leased_imported(
    device: &rune_gpu::Device,
    id: u64,
) -> (Arc<Imported>, Weak<()>) {
    let surface = NativeSurface::new();
    surface
        .push_bytes(
            ByteFrame {
                width: 4,
                height: 4,
                format: Format::Bgra,
                color: ColorInfo::default(),
                planes: [vec![0u8; 4 * 4 * 4], Vec::new()],
            },
            id,
        )
        .expect("push 4x4 BGRA test frame");
    let (frame, _, _) = surface.latest_snapshot().expect("snapshot");
    let tex = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("pending-submit-test"),
        size: rune_gpu::Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: rune_gpu::TextureFormat::Bgra8Unorm,
        usage: rune_gpu::TextureUsages::TEXTURE_BINDING | rune_gpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let lease = Arc::new(());
    let weak = Arc::downgrade(&lease);
    let imported = Arc::new(Imported {
        frame,
        textures: [tex.clone(), tex],
        reusable: true,
        _lease: Some(lease),
        import_path: SurfaceImportPath::Copy,
        #[cfg(target_os = "android")]
        ycbcr: None,
    });
    (imported, weak)
}

#[test]
fn record_pending_retains_more_than_64_tracked_frames_and_dedups_residency() {
    let Some(device) = test_device() else { return };
    let mut importer = SurfaceImporter::new(&device);
    const COUNT: usize = 100;
    const FRAME_BYTES: u64 = 4 * 4 * 4;

    let mut leases = Vec::with_capacity(COUNT);
    let mut first = None;
    for i in 0..COUNT {
        let (imported, weak) = make_leased_imported(&device, i as u64);
        if i == 0 {
            first = Some(imported.clone());
        }
        importer.cache.insert(
            i,
            CachedImport {
                imported: imported.clone(),
                revision: i as u64 + 1,
                direct: true,
                last_direct_gen: 0,
            },
        );
        importer.record_pending(&imported);
        leases.push(weak);
    }
    // Re-recording an already-pending frame must not duplicate it.
    if let Some(first) = first.take() {
        importer.record_pending(&first);
    }

    assert!(importer.has_pending_submit());
    let res = importer.residency();
    assert_eq!(res.allocated_bytes, COUNT as u64 * FRAME_BYTES);
    assert_eq!(res.used_bytes, COUNT as u64 * FRAME_BYTES);
    assert_eq!(res.in_flight_bytes, COUNT as u64 * FRAME_BYTES);
    assert_eq!(res.pinned_bytes, 0);
    assert_eq!(res.evictable_bytes, 0);
    assert_eq!(res.allocations, COUNT as u32);

    // Simulate the oldest 40 surfaces being replaced in `cache` before `submit` runs:
    // `pending_submit` must still hold every single lease until the submission finishes.
    for i in 0..40 {
        importer.cache.remove(&i);
    }
    for (i, weak) in leases.iter().enumerate() {
        assert!(weak.strong_count() > 0, "frame {i} lease was evicted before submit");
    }

    let drained = importer.take_pending_submit();
    assert!(!importer.has_pending_submit());
    assert_eq!(drained.len(), COUNT);
    for (i, imp) in drained.iter().enumerate() {
        assert_eq!(imp.frame.id, i as u64);
    }

    importer.cache.clear();
    drop(drained);
    for (i, weak) in leases.iter().enumerate() {
        assert_eq!(weak.strong_count(), 0, "frame {i} lease leaked after submit drain");
    }
}

#[test]
fn clear_releases_all_pending_submit_frames() {
    let Some(device) = test_device() else { return };
    let mut importer = SurfaceImporter::new(&device);
    let mut leases = Vec::with_capacity(80);
    for i in 0..80 {
        let (imported, weak) = make_leased_imported(&device, i);
        importer.record_pending(&imported);
        leases.push(weak);
    }
    assert!(importer.has_pending_submit());
    importer.clear();
    assert!(!importer.has_pending_submit());
    for (i, weak) in leases.iter().enumerate() {
        assert_eq!(weak.strong_count(), 0, "frame {i} lease survived clear()");
    }
}
