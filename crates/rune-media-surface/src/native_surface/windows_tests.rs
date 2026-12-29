#![allow(unsafe_code)]

use super::*;
use crate::native_surface::gpu_tests::{Gpu, OFFSCREEN_FORMAT, Offscreen, draw, render};
use rune_gpu::win_com::{
    D3D12_FENCE_FLAG_SHARED, D3D12_HEAP_FLAG_SHARED, D3D12_HEAP_PROPERTIES,
    D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_DESC, D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS,
    D3D12_RESOURCE_STATE_COMMON, D3D12_TEXTURE_LAYOUT_UNKNOWN, DXGI_FORMAT,
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_FORMAT_P010, DXGI_SAMPLE_DESC,
};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

static TEST_ID: AtomicU64 = AtomicU64::new(1);

fn unique_name(prefix: &str) -> String {
    let pid = std::process::id();
    let seq = TEST_ID.fetch_add(1, Ordering::Relaxed);
    format!("Local\\rune-media-test-{prefix}-{pid}-{seq}")
}

struct ProducerTexture {
    name: String,
    size: [u32; 2],
    _resource: ID3D12Resource,
    handle: HANDLE,
}

impl Drop for ProducerTexture {
    fn drop(&mut self) {
        // SAFETY: `handle` was created by `CreateSharedHandle` and is owned uniquely here.
        unsafe { CloseHandle(self.handle) };
    }
}

struct TestSharedFence {
    name: String,
    fence: ID3D12Fence,
    handle: HANDLE,
}

impl Drop for TestSharedFence {
    fn drop(&mut self) {
        // SAFETY: `handle` was created by `CreateSharedHandle` and is owned uniquely here.
        unsafe { CloseHandle(self.handle) };
    }
}

fn make_shared_texture(
    device: &rune_gpu::Device,
    prefix: &str,
    width: u32,
    height: u32,
) -> ProducerTexture {
    let raw = device.try_raw_d3d12_device().expect("DX12 backend");
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        ..Default::default()
    };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Alignment: 0,
        Width: u64::from(width),
        Height: height,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS,
    };
    let mut resource: Option<ID3D12Resource> = None;
    // SAFETY: valid descriptors and out-pointer on live D3D12 device.
    unsafe {
        raw.CreateCommittedResource(
            &heap,
            D3D12_HEAP_FLAG_SHARED,
            &desc,
            D3D12_RESOURCE_STATE_COMMON,
            None,
            &mut resource,
        )
    }
    .expect("CreateCommittedResource shared");
    let resource = resource.expect("shared resource");
    let name = unique_name(prefix);
    // SAFETY: creates a named shared NT handle for the live resource.
    let handle =
        unsafe { raw.CreateSharedHandle(&resource, None, GENERIC_ALL, Some(wide_nul(&name).as_ptr())) }
            .expect("CreateSharedHandle texture");
    ProducerTexture {
        name,
        size: [width, height],
        _resource: resource,
        handle,
    }
}

fn make_shared_fence(device: &rune_gpu::Device, prefix: &str) -> TestSharedFence {
    let raw = device.try_raw_d3d12_device().expect("DX12 backend");
    // SAFETY: creates a shared fence starting at 0 on a live D3D12 device.
    let fence: ID3D12Fence =
        unsafe { raw.CreateFence(0, D3D12_FENCE_FLAG_SHARED) }.expect("CreateFence shared");
    let name = unique_name(prefix);
    // SAFETY: creates a named shared NT handle for the live fence.
    let handle =
        unsafe { raw.CreateSharedHandle(&fence, None, GENERIC_ALL, Some(wide_nul(&name).as_ptr())) }
            .expect("CreateSharedHandle fence");
    TestSharedFence {
        name,
        fence,
        handle,
    }
}

fn wait_zero(gpu: &Gpu, counter: &std::sync::atomic::AtomicUsize, label: &str) {
    let deadline = rune_core::time::now() + Duration::from_secs(5);
    while counter.load(Ordering::SeqCst) != 0 {
        gpu.assert_alive();
        assert!(rune_core::time::now() < deadline, "{label} stayed non-zero");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn shared_importer_pools_copies_and_prunes_on_resize_and_clear() {
    let Some(gpu) = Gpu::headless_wgpu() else {
        return;
    };
    let mut renderer = SurfaceRenderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let surface = NativeSurface::new();
    let fence = make_shared_fence(&gpu.device, "fence");

    // 1. Streaming 10 synchronous frames cycling 2 shared textures at 16x16 reuses leased
    // slots (2 slots when frames complete synchronously, always <= COPY_SLOTS) and keeps
    // Prepared::binds bounded well below KEPT_BINDS.
    let ring_16 = [
        make_shared_texture(&gpu.device, "t16a", 16, 16),
        make_shared_texture(&gpu.device, "t16b", 16, 16),
    ];
    let mut frame_id = 0u64;
    for i in 0..10usize {
        frame_id += 1;
        let tex = &ring_16[i % ring_16.len()];
        surface
            .push_shared(
                SharedTexture::named(&tex.name, tex.size[0], tex.size[1])
                    .release_fence(&fence.name, frame_id),
                frame_id,
            )
            .unwrap();
        let _ = render(
            &gpu,
            &mut renderer,
            &[draw(&surface, [0.0, 0.0, 16.0, 16.0])],
            (16, 16),
        );
    }
    let imp = renderer
        .windows_importer()
        .expect("windows importer created");
    let in_flight = imp.in_flight_fences_counter();
    assert_eq!(
        imp.cached_texture_names().len(),
        2,
        "only the 2 active shared handles stay cached"
    );
    assert_eq!(imp.cached_fence_count(), 1);
    let pools = imp.copy_pool_counts();
    assert_eq!(pools.len(), 1);
    assert_eq!(pools[0].0, surface.key());
    assert_eq!(pools[0].1, [16, 16]);
    assert!(
        pools[0].2 <= COPY_SLOTS && pools[0].2 >= 2,
        "expected 2..={COPY_SLOTS} pooled slots, got {}",
        pools[0].2
    );
    assert!(
        renderer.kept_bind_counts()[0] < COPY_SLOTS,
        "bind cache stays capped to the copy ring"
    );
    // SAFETY: plain read of the completed fence value after render() polled the device.
    assert!(unsafe { fence.fence.GetCompletedValue() } >= frame_id);

    // 2. Resizing to 32x32 immediately evicts old 16x16 shared handles, resets the owned copy
    // ring to 1 slot at 32x32, and clears stale 16x16 entries from Prepared::binds.
    let tex_32_old = make_shared_texture(&gpu.device, "t32old", 32, 32);
    frame_id += 1;
    surface
        .push_shared(
            SharedTexture::named(&tex_32_old.name, 32, 32).release_fence(&fence.name, frame_id),
            frame_id,
        )
        .unwrap();
    let _ = render(
        &gpu,
        &mut renderer,
        &[draw(&surface, [0.0, 0.0, 32.0, 32.0])],
        (32, 32),
    );
    let imp = renderer.windows_importer().unwrap();
    assert_eq!(
        imp.cached_texture_names(),
        vec![tex_32_old.name.as_str()],
        "old-size shared handles evicted immediately"
    );
    assert_eq!(
        imp.copy_pool_counts(),
        vec![(surface.key(), [32, 32], 1)],
        "copy ring reset lazily on resize"
    );
    assert_eq!(
        renderer.kept_bind_counts(),
        vec![0],
        "old-size bind groups cleared on resize"
    );

    // 3. Switching to new texture names at the same 32x32 size evicts abandoned names after
    // STALE_IMPORTS imports.
    let tex_32_new = make_shared_texture(&gpu.device, "t32new", 32, 32);
    for _ in 0..=STALE_IMPORTS {
        frame_id += 1;
        surface
            .push_shared(
                SharedTexture::named(&tex_32_new.name, 32, 32).release_fence(&fence.name, frame_id),
                frame_id,
            )
            .unwrap();
        let _ = render(
            &gpu,
            &mut renderer,
            &[draw(&surface, [0.0, 0.0, 32.0, 32.0])],
            (32, 32),
        );
    }
    let imp = renderer.windows_importer().unwrap();
    assert_eq!(
        imp.cached_texture_names(),
        vec![tex_32_new.name.as_str()],
        "abandoned same-size handle evicted"
    );
    assert!(imp.copy_pool_counts()[0].2 <= COPY_SLOTS);
    assert!(renderer.kept_bind_counts()[0] < COPY_SLOTS);

    // 4. Clearing the surface drops cached handles, fences, and copy ring on the next prepare,
    // and wakes CompletionWorker so the retired ID3D12Fence drops on an idle window without
    // requiring any further frames or manual device.poll().
    surface.clear();
    renderer.prepare(
        &gpu.device,
        &gpu.queue,
        &[draw(&surface, [0.0, 0.0, 32.0, 32.0])],
        (32, 32),
    );
    let imp = renderer.windows_importer().unwrap();
    assert!(
        imp.cached_texture_names().is_empty(),
        "cleared surface retains no shared textures"
    );
    assert_eq!(
        imp.cached_fence_count(),
        0,
        "cleared surface retains no active fences"
    );
    assert!(
        imp.copy_pool_counts().is_empty(),
        "cleared surface retains no owned copy ring"
    );
    assert!(renderer.kept_bind_counts().is_empty());
    wait_zero(&gpu, &in_flight, "retired fence on idle window");
    // SAFETY: plain read of the completed fence value.
    assert!(unsafe { fence.fence.GetCompletedValue() } >= frame_id);
}

#[test]
fn shared_fence_zero_and_renderer_drop_retire_safely() {
    let Some(gpu) = Gpu::headless_wgpu() else {
        return;
    };
    let surface = NativeSurface::new();
    let tex = make_shared_texture(&gpu.device, "zero", 16, 16);
    let fence = make_shared_fence(&gpu.device, "zero-fence");

    // Signal value 0 (already <= initial GetCompletedValue() == 0) then immediately drop the
    // SurfaceRenderer while the copy + Signal are queued on the GPU.
    let in_flight = {
        let mut renderer = SurfaceRenderer::new(&gpu.device, OFFSCREEN_FORMAT);
        surface
            .push_shared(
                SharedTexture::named(&tex.name, 16, 16).release_fence(&fence.name, 0),
                0,
            )
            .unwrap();
        let target = Offscreen::new(&gpu.device, 16, 16);
        renderer.prepare(
            &gpu.device,
            &gpu.queue,
            &[draw(&surface, [0.0, 0.0, 16.0, 16.0])],
            (16, 16),
        );
        assert_eq!(surface.last_error(), None);
        let in_flight = renderer
            .windows_importer()
            .unwrap()
            .in_flight_fences_counter();
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                    view: &target.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: rune_gpu::Operations {
                        load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT),
                        store: rune_gpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            renderer.draw(&mut pass, 0);
        }
        renderer.submit(&gpu.queue, encoder);

        // Also queue a higher value right before dropping SurfaceRenderer with no wait.
        surface
            .push_shared(
                SharedTexture::named(&tex.name, 16, 16).release_fence(&fence.name, 7),
                7,
            )
            .unwrap();
        renderer.prepare(
            &gpu.device,
            &gpu.queue,
            &[draw(&surface, [0.0, 0.0, 16.0, 16.0])],
            (16, 16),
        );
        assert_eq!(surface.last_error(), None);
        in_flight
        // `renderer` drops here, retiring the signaled fence behind an empty wgpu barrier.
    };

    // Once the device polls, the barrier submission completes and drops the retained fence.
    gpu.device
        .poll(rune_gpu::PollType::wait_indefinitely())
        .unwrap();
    gpu.assert_alive();
    assert_eq!(
        in_flight.load(Ordering::SeqCst),
        0,
        "dropped importer's retired fence must release after GPU work"
    );
    // SAFETY: plain read of the completed fence value.
    assert!(unsafe { fence.fence.GetCompletedValue() } >= 7);
}

#[test]
fn shared_importer_batches_multiple_surfaces_and_fence_retirement_into_one_submit() {
    let Some(gpu) = Gpu::headless_wgpu() else {
        return;
    };
    let mut renderer = SurfaceRenderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let surfaces = [
        NativeSurface::new(),
        NativeSurface::new(),
        NativeSurface::new(),
    ];
    let textures = [
        make_shared_texture(&gpu.device, "batch-a", 16, 16),
        make_shared_texture(&gpu.device, "batch-b", 16, 16),
        make_shared_texture(&gpu.device, "batch-c", 16, 16),
    ];
    let fences = [
        make_shared_fence(&gpu.device, "batch-fa"),
        make_shared_fence(&gpu.device, "batch-fb"),
        make_shared_fence(&gpu.device, "batch-fc"),
    ];

    // 1. Preparing 3 distinct shared surfaces in one frame uses 1 batched queue.submit.
    for i in 0..3 {
        surfaces[i]
            .push_shared(
                SharedTexture::named(&textures[i].name, 16, 16)
                    .release_fence(&fences[i].name, 10 + i as u64),
                10 + i as u64,
            )
            .unwrap();
    }
    let draws: Vec<_> = surfaces
        .iter()
        .enumerate()
        .map(|(i, s)| draw(s, [i as f32 * 16.0, 0.0, 16.0, 16.0]))
        .collect();
    renderer.prepare(&gpu.device, &gpu.queue, &draws, (48, 16));
    let imp = renderer.windows_importer().expect("windows importer");
    assert_eq!(
        imp.submit_count(),
        1,
        "3 shared surfaces in one prepare must batch into 1 submit"
    );

    gpu.device
        .poll(rune_gpu::PollType::wait_indefinitely())
        .unwrap();
    for i in 0..3 {
        // SAFETY: plain read of completed fence value after poll.
        assert!(unsafe { fences[i].fence.GetCompletedValue() } >= 10 + i as u64);
    }

    // 2. Preparing unchanged frames submits nothing.
    renderer.prepare(&gpu.device, &gpu.queue, &draws, (48, 16));
    assert_eq!(
        renderer.windows_importer().unwrap().submit_count(),
        1,
        "unchanged frames must perform 0 submits"
    );

    // 3. Switching surface 0's release fence while copying merges the old fence retirement into
    //    the copy submission (1 submit total, not 2).
    let replacement = make_shared_fence(&gpu.device, "batch-fa-v2");
    surfaces[0]
        .push_shared(
            SharedTexture::named(&textures[0].name, 16, 16).release_fence(&replacement.name, 20),
            20,
        )
        .unwrap();
    renderer.prepare(&gpu.device, &gpu.queue, &draws, (48, 16));
    let imp = renderer.windows_importer().unwrap();
    let in_flight = imp.in_flight_fences_counter();
    assert_eq!(
        imp.submit_count(),
        2,
        "fence retirement must piggyback on the copy submission"
    );
    wait_zero(&gpu, &in_flight, "piggybacked retired fence");
    // SAFETY: plain read of completed fence value.
    assert!(unsafe { replacement.fence.GetCompletedValue() } >= 20);
}

fn try_make_shared_d3d12_array(
    device: &rune_gpu::Device,
    width: u32,
    height: u32,
    array_size: u16,
    dxgi_format: DXGI_FORMAT,
) -> Option<ID3D12Resource> {
    use rune_gpu::win_com::D3D12_RESOURCE_FLAG_NONE;

    let raw = device.try_raw_d3d12_device()?;
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        ..Default::default()
    };
    for flags in [
        D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS,
        D3D12_RESOURCE_FLAG_NONE,
    ] {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Alignment: 0,
            Width: u64::from(width),
            Height: height,
            DepthOrArraySize: array_size,
            MipLevels: 1,
            Format: dxgi_format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: flags,
        };
        let mut resource: Option<ID3D12Resource> = None;
        // SAFETY: valid descriptors and out-pointer on live D3D12 device.
        if unsafe {
            raw.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_SHARED,
                &desc,
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut resource,
            )
        }
        .is_ok()
            && let Some(res) = resource
        {
            return Some(res);
        }
    }
    None
}

#[test]
fn shared_d3d12_bgra_nv12_and_p010_array_slices_import_with_color_and_peak_nits() {
    let Some((device, queue)) = super::super::importer_tests::headless_wgpu_with_16bit_norm()
    else {
        return;
    };
    let mut renderer = SurfaceRenderer::new(&device, rune_gpu::TextureFormat::Rgba16Float);
    let surface = NativeSurface::new();

    // BGRA8 2-slice array works on every D3D12 adapter (including WARP).
    if let Some(bgra_res) =
        try_make_shared_d3d12_array(&device, 16, 16, 2, DXGI_FORMAT_B8G8R8A8_UNORM)
    {
        let bgra = SharedTexture::from_d3d12_resource(&bgra_res, 1).unwrap();
        assert_eq!(bgra.format(), Format::Bgra);
        assert_eq!(bgra.array_slice_index(), 1);
        assert!(SharedTexture::from_d3d12_resource(&bgra_res, 2).is_err());
        surface.push_shared(bgra, 1).unwrap();
        renderer.prepare(
            &device,
            &queue,
            &[draw(&surface, [0.0, 0.0, 16.0, 16.0])],
            (16, 16),
        );
        assert_eq!(surface.last_error(), None);
        device.poll(rune_gpu::PollType::wait_indefinitely()).unwrap();
    }

    // NV12 2-slice texture array via safe SharedTexture::from_d3d12_resource(.., slice = 1).
    if let Some(nv12_res) = try_make_shared_d3d12_array(&device, 16, 16, 2, DXGI_FORMAT_NV12) {
        let nv12_color = ColorInfo {
            matrix: Matrix::Bt709,
            transfer: Transfer::Bt709,
            gamut: ColorGamut::Srgb,
        };
        let nv12 = SharedTexture::from_d3d12_resource(&nv12_res, 1)
            .unwrap()
            .with_full_range(true)
            .with_color(nv12_color);
        assert_eq!(nv12.format(), Format::Nv12Full);
        assert_eq!(nv12.array_slice_index(), 1);
        assert!(SharedTexture::from_d3d12_resource(&nv12_res, 2).is_err());

        surface.push_shared(nv12, 2).unwrap();
        let frame = surface.latest().unwrap();
        assert_eq!(frame.format, Format::Nv12Full);
        assert_eq!(frame.color, nv12_color);
        assert_eq!(frame.hdr_peak_nits, None);

        renderer.prepare(
            &device,
            &queue,
            &[draw(&surface, [0.0, 0.0, 16.0, 16.0])],
            (16, 16),
        );
        assert_eq!(surface.last_error(), None);
        device.poll(rune_gpu::PollType::wait_indefinitely()).unwrap();
    }

    // P010 HDR BT.2020 PQ 2-slice array via GpuFrame::from_d3d12_resource.
    if let Some(p010_res) = try_make_shared_d3d12_array(&device, 16, 16, 2, DXGI_FORMAT_P010) {
        let hdr_color = ColorInfo {
            matrix: Matrix::Bt2020,
            transfer: Transfer::Pq,
            gamut: ColorGamut::Bt2020,
        };
        let p010 = GpuFrame::from_d3d12_resource(&p010_res, 1)
            .unwrap()
            .with_color(hdr_color)
            .with_hdr_peak_nits(2500.0);
        surface.push_gpu_frame(p010, 3).unwrap();
        let frame = surface.latest().unwrap();
        assert_eq!(frame.format, Format::P010Video);
        assert_eq!(frame.color, hdr_color);
        assert_eq!(frame.hdr_peak_nits, Some(2500.0));

        renderer.prepare(
            &device,
            &queue,
            &[draw(&surface, [0.0, 0.0, 16.0, 16.0])],
            (16, 16),
        );
        assert_eq!(surface.last_error(), None);
        device.poll(rune_gpu::PollType::wait_indefinitely()).unwrap();
    }
}

#[test]
fn d3d11_shared_texture_and_frame_bridge_nv12_p010_slices() {
    use rune_gpu::win_com::{
        D3D11_BIND_DECODER, D3D11_BIND_SHADER_RESOURCE, D3D11_RESOURCE_MISC_SHARED,
        D3D11_RESOURCE_MISC_SHARED_NTHANDLE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    };

    let Some((device, queue)) = super::super::importer_tests::headless_wgpu_with_16bit_norm()
    else {
        return;
    };
    let Some((_, luid)) = rune_gpu::d3d11_interop::d3d12_device_luid(&device) else {
        return;
    };
    let Ok(d3d11) = rune_gpu::d3d11_interop::create_d3d11_device_for_luid(luid, false, true) else {
        return;
    };

    // 1. Non-shared D3D11 NV12 texture is rejected by from_d3d11_texture and imported via
    //    D3d11FrameBridge with crop + automatic ProducerFence + independent on_release.
    //    D3D11 requires `D3D11_BIND_DECODER` for `NV12` arrays (`ArraySize > 1`); adapters without
    //    decoder binding support (such as WARP) fall back to a single-slice SRV texture.
    let mut created_nv12 = None;
    for (array_size, bind_flags) in [
        (4u32, D3D11_BIND_DECODER.0 as u32),
        (1u32, D3D11_BIND_SHADER_RESOURCE.0 as u32),
    ] {
        let non_shared_desc = D3D11_TEXTURE2D_DESC {
            Width: 16,
            Height: 16,
            MipLevels: 1,
            ArraySize: array_size,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: bind_flags,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut tex: Option<ID3D11Texture2D> = None;
        // SAFETY: valid descriptor and out-pointer on live D3D11 device.
        let res = unsafe { d3d11.device.CreateTexture2D(&non_shared_desc, None, Some(&mut tex)) };
        if let (Ok(()), Some(tex)) = (res, tex) {
            created_nv12 = Some((tex, array_size));
            break;
        }
    }
    let (non_shared, array_size) = created_nv12.expect("CreateTexture2D non-shared NV12");
    assert!(
        SharedTexture::from_d3d11_texture(&non_shared, 0)
            .unwrap_err()
            .contains("D3D11_RESOURCE_MISC_SHARED_NTHANDLE")
    );

    let mut bridge = D3d11FrameBridge::new(&d3d11.device).expect("D3d11FrameBridge");
    let d3d11_ctx: ID3D11DeviceContext = d3d11.context.cast().expect("ID3D11DeviceContext");
    let released = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut renderer = SurfaceRenderer::new(&device, OFFSCREEN_FORMAT);
    let surface = NativeSurface::new();

    for seq in 1..=6u64 {
        let r = released.clone();
        let frame = bridge
            .import_slice_rect(
                &d3d11_ctx,
                &non_shared,
                (seq % u64::from(array_size)) as u32,
                [0, 0, 12, 12],
            )
            .unwrap()
            .with_color(ColorInfo {
                matrix: Matrix::Bt709,
                transfer: Transfer::Bt709,
                gamut: ColorGamut::Srgb,
            })
            .on_release(move || {
                r.fetch_add(1, Ordering::SeqCst);
            });
        assert_eq!(frame.size(), [12, 12]);
        assert_eq!(frame.format(), Format::Nv12Video);
        assert!(frame.has_producer_fence());
        surface.push_shared(frame, seq).unwrap();
        renderer.prepare(
            &device,
            &queue,
            &[draw(&surface, [0.0, 0.0, 12.0, 12.0])],
            (12, 12),
        );
        assert_eq!(surface.last_error(), None);
        device.poll(rune_gpu::PollType::wait_indefinitely()).unwrap();
    }
    assert!(
        bridge.slot_count() <= 2,
        "synchronous frames reuse pooled bridge slots: {}",
        bridge.slot_count()
    );
    assert_eq!(
        released.load(Ordering::SeqCst),
        6,
        "user on_release composes independently with bridge slot lease"
    );
    assert!(renderer.windows_importer().unwrap().cached_texture_count() <= 2);

    // 2. Shared D3D11 P010 texture (D3D11_RESOURCE_MISC_SHARED_NTHANDLE) imports directly via
    //    SharedTexture::from_d3d11_texture without a D3D11 copy.
    let shared_p010_desc = D3D11_TEXTURE2D_DESC {
        Width: 16,
        Height: 16,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_P010,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: (D3D11_RESOURCE_MISC_SHARED.0 | D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0) as u32,
    };
    let mut shared_p010: Option<ID3D11Texture2D> = None;
    // SAFETY: valid descriptor and out-pointer on live D3D11 device.
    let created = unsafe {
        d3d11
            .device
            .CreateTexture2D(&shared_p010_desc, None, Some(&mut shared_p010))
    };
    if let (Ok(()), Some(tex)) = (created, shared_p010) {
        let hdr = ColorInfo {
            matrix: Matrix::Bt2020,
            transfer: Transfer::Pq,
            gamut: ColorGamut::Bt2020,
        };
        let frame = SharedTexture::from_d3d11_texture(&tex, 0)
            .unwrap()
            .with_color(hdr)
            .with_hdr_peak_nits(1000.0);
        assert_eq!(frame.format(), Format::P010Video);
        surface.push_shared(frame, 10).unwrap();
        renderer.prepare(
            &device,
            &queue,
            &[draw(&surface, [0.0, 0.0, 16.0, 16.0])],
            (16, 16),
        );
        assert_eq!(surface.last_error(), None);
        device.poll(rune_gpu::PollType::wait_indefinitely()).unwrap();
    }
}

#[test]
fn shared_importer_reuses_cached_hal_wrappers_caps_opened_at_6_and_trims_idle_copy_ring() {
    let Some(gpu) = Gpu::headless_wgpu() else {
        return;
    };
    let mut renderer = SurfaceRenderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let surface = NativeSurface::new();
    let ring = [
        make_shared_texture(&gpu.device, "hal-wrap-a", 16, 16),
        make_shared_texture(&gpu.device, "hal-wrap-b", 16, 16),
    ];

    // 1. Streaming 12 frames over 2 shared textures wraps each shared ID3D12Resource once (2 wraps total).
    for i in 1..=12u64 {
        let tex = &ring[(i as usize) % ring.len()];
        surface
            .push_shared(SharedTexture::named(&tex.name, 16, 16), i)
            .unwrap();
        let _ = render(
            &gpu,
            &mut renderer,
            &[draw(&surface, [0.0, 0.0, 16.0, 16.0])],
            (16, 16),
        );
    }
    assert_eq!(
        renderer.windows_importer().unwrap().source_wrap_count(),
        2,
        "CachedTexture must reuse its rune_gpu::Texture HAL wrapper across frames"
    );

    // 2. Opening 8 distinct shared textures caps cached shared handles at OPENED == 6.
    let burst: Vec<_> = (0..8)
        .map(|i| make_shared_texture(&gpu.device, &format!("cap6-{i}"), 16, 16))
        .collect();
    let mut held = Vec::new();
    for (idx, tex) in burst.iter().enumerate() {
        surface
            .push_shared(SharedTexture::named(&tex.name, 16, 16), 100 + idx as u64)
            .unwrap();
        if idx < 3 {
            // Hold 3 ImportedSurface leases simultaneously so CopyRing grows to COPY_SLOTS (3).
            held.push(
                renderer
                    .surface_texture(&gpu.queue, &surface)
                    .unwrap()
                    .unwrap(),
            );
        } else {
            let _ = renderer.surface_texture(&gpu.queue, &surface).unwrap();
        }
    }
    gpu.device
        .poll(rune_gpu::PollType::wait_indefinitely())
        .unwrap();
    let imp = renderer.windows_importer().unwrap();
    assert_eq!(
        imp.cached_texture_count(),
        6,
        "OPENED cap must hold at 6 shared handles"
    );
    assert_eq!(
        imp.copy_pool_counts(),
        vec![(surface.key(), [16, 16], COPY_SLOTS)]
    );

    // 3. Once leases drop and pending imports are submitted and completed on the GPU, trim_unused
    //    shrinks CopyRing 3 -> 1.
    drop(held);
    let drain_enc = gpu.device.create_command_encoder(&Default::default());
    renderer.submit(&gpu.queue, drain_enc);
    gpu.device
        .poll(rune_gpu::PollType::wait_indefinitely())
        .unwrap();
    renderer.trim_unused();
    assert_eq!(
        renderer.windows_importer().unwrap().copy_pool_counts(),
        vec![(surface.key(), [16, 16], 1)],
        "trim_unused must shrink idle CopyRing from COPY_SLOTS (3) down to 1"
    );
}

#[cfg(feature = "dx12-backend")]
#[test]
fn import_decoded_tracks_combined_shader_resource_state() {
    use rune_gpu::win_com::{
        D3D12_FENCE_FLAG_NONE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
    };

    let Some(gpu) = Gpu::headless_wgpu() else {
        return;
    };
    let Some(raw) = gpu.device.try_raw_d3d12_device() else {
        return;
    };
    let Some(resource) = try_make_shared_d3d12_array(&gpu.device, 16, 16, 1, DXGI_FORMAT_NV12)
    else {
        return;
    };
    // SAFETY: plain non-shared fences on the live D3D12 device; `ready` is signaled to 1 before
    // `import_decoded` queues a wait on value 1 so the command queue never blocks.
    let (ready, release) = unsafe {
        let ready: ID3D12Fence = raw.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        ready.Signal(1).unwrap();
        let release: ID3D12Fence = raw.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        (ready, release)
    };
    let planes = Arc::new(DecodedPlanes {
        resource,
        size: [16, 16],
        format: Format::Nv12Video,
        crop: None,
        fences: Some(Arc::new(VideoFences { ready, release })),
        d3d12_sync: None,
        device: raw.as_raw() as usize,
    });
    let expected =
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
    let mut importer = Importer::new(&gpu.device).unwrap();
    let textures = importer.import_decoded(&gpu.queue, &planes, 1).unwrap();
    for (plane, tex) in textures.iter().enumerate() {
        let raw_tex = tex.raw_dx12().expect("DX12 decoded plane texture");
        assert_eq!(raw_tex.committed_subresource_state(plane as u32), expected);
    }

    let mut renderer = SurfaceRenderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let surface = NativeSurface::new();
    surface.push_decoded(
        planes.clone(),
        1,
        1,
        Format::Nv12Video,
        ColorInfo::default(),
        None,
        Orient::default(),
    );
    let _ = render(
        &gpu,
        &mut renderer,
        &[draw(&surface, [0.0, 0.0, 16.0, 16.0])],
        (16, 16),
    );
    let drain_enc = gpu.device.create_command_encoder(&Default::default());
    renderer.submit(&gpu.queue, drain_enc);
    gpu.device
        .poll(rune_gpu::PollType::wait_indefinitely())
        .unwrap();
    assert_eq!(surface.last_error(), None);
    let cached = renderer
        .windows_importer()
        .unwrap()
        .cached_decoded_planes(&planes)
        .expect("renderer cached decoded NV12 planes");
    for (plane, tex) in cached.iter().enumerate() {
        let raw_tex = tex.raw_dx12().expect("DX12 decoded plane texture");
        assert_eq!(raw_tex.committed_subresource_state(plane as u32), expected);
    }
    // SAFETY: plain read of the completed fence value after draining past `release_decoded`.
    let completed = unsafe { planes.fences.as_ref().unwrap().release.GetCompletedValue() };
    assert_ne!(
        completed,
        u64::MAX,
        "release fence returned UINT64_MAX (DXGI device removed)"
    );
    assert!(
        completed >= 1,
        "expected release fence >= 1, got {completed}"
    );
}

#[test]
fn from_raw_nt_handle_preserves_caller_handle_on_error() {
    use rune_win32::Win32::System::Threading::{CreateEventW, SetEvent};

    assert!(
        // SAFETY: null is explicitly rejected without closing.
        unsafe { SharedTexture::from_raw_nt_handle(std::ptr::null_mut(), 16, 16, Format::Bgra) }
            .is_err()
    );
    assert!(
        // SAFETY: INVALID_HANDLE_VALUE is explicitly rejected without closing.
        unsafe {
            SharedTexture::from_raw_nt_handle(
                std::ptr::without_provenance_mut((-1_isize) as usize),
                16,
                16,
                Format::Bgra,
            )
        }
        .is_err()
    );

    // SAFETY: creates a live unnamed Win32 event handle uniquely owned by this test.
    let raw_ev = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
    assert!(!raw_ev.is_null(), "CreateEventW returned null");

    for cpu_only in [Format::Rgbx, Format::Bgrx] {
        // SAFETY: `raw_ev` is a live uniquely owned Win32 handle; `Err` must leave it open.
        let err = unsafe { SharedTexture::from_raw_nt_handle(raw_ev, 16, 16, cpu_only) }.unwrap_err();
        assert!(err.contains("CPU ByteFrame"), "{cpu_only:?}: {err}");
    }
    // SAFETY: `raw_ev` is still a live uniquely owned Win32 handle; `Err` must leave it open.
    assert!(unsafe { SharedTexture::from_raw_nt_handle(raw_ev, 0, 16, Format::Bgra) }.is_err());
    // SAFETY: `raw_ev` is still a live uniquely owned Win32 handle; `Err` must leave it open.
    assert!(unsafe { SharedTexture::from_raw_nt_handle(raw_ev, 15, 16, Format::Nv12Video) }.is_err());

    // Proves `from_raw_nt_handle` did not close `raw_ev` on any of the `Err` paths above.
    // SAFETY: `raw_ev` remains live and uniquely owned by this test until `CloseHandle` below.
    assert_ne!(unsafe { SetEvent(raw_ev) }, 0, "handle must remain open after Err returns");
    // SAFETY: closes the still-owned event handle once.
    assert_ne!(unsafe { CloseHandle(raw_ev) }, 0, "caller CloseHandle must succeed once");
}
