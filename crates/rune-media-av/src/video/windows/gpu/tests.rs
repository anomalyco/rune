use super::super::inbox::{Decoded, Inbox, Pic, Pick};
use super::*;
use crate::native_surface::{ByteFrame, ColorInfo, Format};

#[test]
fn a_slot_is_writable_once_its_picture_is_drawn_or_never_will_be() {
    // Written as 7, and Rune has drawn up to 6: a draw of 7 or later frees it.
    assert!(!writable(1, 7, 6));
    assert!(writable(1, 7, 7));
    assert!(writable(1, 7, 9));
    // Handed back undrawn: free with no draw.
    assert!(writable(1, UNREAD, 6));
    // The queue, the surface or a draw in flight still holds the picture.
    assert!(!writable(2, UNREAD, 6));
    assert!(!writable(2, 7, 9));
}

/// A ring's bookkeeping without D3D: the value of the picture in each slot, written and freed
/// by the ring's own rules. A picture's time stands for its value.
struct Slots {
    values: [u64; RING],
    written: u64,
}

impl Slots {
    /// `Ring::take` and `Ring::signal`: a picture goes into a slot nothing in `inbox` holds.
    fn write(&mut self, inbox: &Inbox, released: u64) -> Option<f64> {
        let held = |value: u64| inbox.frames.iter().chain(&inbox.unread).any(|f| f.pts == value as f64);
        let slot = self.values.iter().position(|v| writable(if held(*v) { 2 } else { 1 }, *v, released))?;
        self.written += 1;
        self.values[slot] = self.written;
        Some(self.written as f64)
    }

    /// `Decoder::reclaim` and `Ring::unread`.
    fn reclaim(&mut self, inbox: &mut Inbox) {
        for dropped in inbox.unread.drain(..) {
            if let Some(value) = self.values.iter_mut().find(|v| **v == dropped.pts as u64) {
                *value = UNREAD;
            }
        }
    }
}

fn picture(generation: u32, pts: f64) -> Decoded {
    let bytes = ByteFrame { width: 2, height: 2, format: Format::Nv12Video, color: ColorInfo::default(), planes: [vec![0; 4], vec![0; 2]] };
    Decoded { generation, pts, picture: Pic::Cpu(bytes) }
}

#[test]
fn a_burst_of_seeks_that_draws_nothing_leaves_a_texture_for_the_last_seek() {
    let mut slots = Slots { values: [UNREAD; RING], written: 0 };
    let mut inbox = Inbox::default();
    // Rune drew nothing since the burst began, so the release fence stands still.
    let released = 0;
    for seek in 1..=4 * RING as u32 {
        // The decoder lands the seek and decodes its first pictures.
        inbox.flush();
        slots.reclaim(&mut inbox);
        for _ in 0..2 {
            let pts = slots.write(&inbox, released).unwrap_or_else(|| panic!("no texture for seek {seek}"));
            inbox.push(picture(seek, pts));
        }
        // The window is a seek ahead by then: it drops them as an earlier seek's, undrawn.
        assert!(inbox.take(seek + 1, Pick::First).is_none());
        slots.reclaim(&mut inbox);
    }
}

#[test]
fn publish_slot_keeps_sequence_and_slot_unchanged_when_signal_fails() {
    let mut seq = 4;
    let mut slot_value = UNREAD;
    // DXGI_ERROR_DEVICE_REMOVED (0x887A0005).
    let err = publish_slot(&mut seq, &mut slot_value, 5, Err(HResult(0x887A_0005_u32 as i32)))
        .expect_err("failed D3D11 Signal must fail the publish");
    assert!(err.starts_with("signal video fence:"), "unexpected error: {err}");
    assert_eq!(seq, 4);
    assert_eq!(slot_value, UNREAD);
    assert!(writable(1, slot_value, 4));

    assert_eq!(publish_slot(&mut seq, &mut slot_value, 5, Ok(())), Ok(5));
    assert_eq!(seq, 5);
    assert_eq!(slot_value, 5);
}

#[test]
fn pack_nv12_into_reuses_allocation_and_concatenates_planes() {
    let mut scratch = Vec::new();
    let y1 = [0x11u8; 64];
    let uv1 = [0x22u8; 32];
    pack_nv12_into(&mut scratch, &y1, &uv1);
    assert_eq!(scratch.len(), y1.len() + uv1.len());
    assert_eq!(&scratch[..y1.len()], &y1);
    assert_eq!(&scratch[y1.len()..], &uv1);
    let ptr = scratch.as_ptr();
    let cap = scratch.capacity();

    let y2 = [0x33u8; 64];
    let uv2 = [0x44u8; 32];
    pack_nv12_into(&mut scratch, &y2, &uv2);
    assert_eq!(scratch.as_ptr(), ptr);
    assert_eq!(scratch.capacity(), cap);
    assert_eq!(&scratch[..y2.len()], &y2);
    assert_eq!(&scratch[y2.len()..], &uv2);

    let y3 = [0x55u8; 8];
    let uv3 = [0x66u8; 4];
    pack_nv12_into(&mut scratch, &y3, &uv3);
    assert_eq!(scratch.as_ptr(), ptr);
    assert_eq!(scratch.capacity(), cap);
    assert_eq!(&scratch[..y3.len()], &y3);
    assert_eq!(&scratch[y3.len()..], &uv3);
}

#[test]
fn pack_nv12_into_shrinks_only_above_hysteresis_and_floor() {
    let floor = UPLOAD_SCRATCH_MIN_CAP;
    let big_y = vec![0xA1u8; floor * 4];
    let big_uv = vec![0xB2u8; floor * 2];
    let mut scratch = Vec::new();
    pack_nv12_into(&mut scratch, &big_y, &big_uv);
    let big_ptr = scratch.as_ptr();
    let big_cap = scratch.capacity();
    assert!(big_cap >= big_y.len() + big_uv.len());

    // Stay within 2x of the requested size: capacity and pointer are preserved.
    let mid_y = &big_y[..floor * 3];
    let mid_uv = &big_uv[..floor];
    pack_nv12_into(&mut scratch, mid_y, mid_uv);
    assert_eq!(scratch.as_ptr(), big_ptr);
    assert_eq!(scratch.capacity(), big_cap);
    assert_eq!(&scratch[..mid_y.len()], mid_y);
    assert_eq!(&scratch[mid_y.len()..], mid_uv);

    // Drop below half of current capacity (and still above the 256 KiB floor): shrink to fit.
    let small_y = &big_y[..floor];
    let small_uv = &big_uv[..floor / 2];
    let small_need = small_y.len() + small_uv.len();
    pack_nv12_into(&mut scratch, small_y, small_uv);
    assert!(scratch.capacity() < big_cap);
    assert!(scratch.capacity() >= small_need && scratch.capacity() <= small_need * 2);
    assert_eq!(&scratch[..small_y.len()], small_y);
    assert_eq!(&scratch[small_y.len()..], small_uv);

    // Empty pack drops an allocation above the floor.
    pack_nv12_into(&mut scratch, &[], &[]);
    assert!(scratch.is_empty());
    assert_eq!(scratch.capacity(), 0);

    // At the 256 KiB floor, shrinking to a tiny payload does not reallocate.
    let mut floored = Vec::new();
    pack_nv12_into(&mut floored, &big_y[..floor], &[]);
    let floor_ptr = floored.as_ptr();
    let floor_cap = floored.capacity();
    pack_nv12_into(&mut floored, &[7u8; 12], &[9u8; 4]);
    assert_eq!(floored.as_ptr(), floor_ptr);
    assert_eq!(floored.capacity(), floor_cap);
    assert_eq!(&floored[..12], &[7u8; 12]);
    assert_eq!(&floored[12..], &[9u8; 4]);
}

#[test]
fn d3d12_sample_eligibility_fails_closed() {
    use rune_gpu::win_com::{
        D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        D3D12_RESOURCE_FLAG_ALLOW_CROSS_ADAPTER, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
        D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE, D3D12_RESOURCE_FLAG_NONE,
        D3D12_TEXTURE_LAYOUT_ROW_MAJOR, D3D12_TEXTURE_LAYOUT_UNKNOWN,
    };
    let base = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Alignment: 0,
        Width: 1920,
        Height: 1088,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_NV12,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_NONE,
    };
    let crop = (0, 0, 1920, 1080);
    assert!(direct::is_d3d12_sample_eligible(&base, 0, Format::Nv12Video, DXGI_FORMAT_NV12, crop));
    let p010 = D3D12_RESOURCE_DESC { Format: DXGI_FORMAT_P010, ..base };
    assert!(direct::is_d3d12_sample_eligible(&p010, 0, Format::P010Video, DXGI_FORMAT_P010, crop));

    // Format mismatch, multi-slice array, non-zero subresource, mips, MSAA, non-2D, flags, layout.
    assert!(!direct::is_d3d12_sample_eligible(&p010, 0, Format::Nv12Video, DXGI_FORMAT_NV12, crop));
    assert!(!direct::is_d3d12_sample_eligible(&D3D12_RESOURCE_DESC { DepthOrArraySize: 4, ..base }, 0, Format::Nv12Video, DXGI_FORMAT_NV12, crop));
    assert!(!direct::is_d3d12_sample_eligible(&base, 1, Format::Nv12Video, DXGI_FORMAT_NV12, crop));
    assert!(!direct::is_d3d12_sample_eligible(&D3D12_RESOURCE_DESC { MipLevels: 2, ..base }, 0, Format::Nv12Video, DXGI_FORMAT_NV12, crop));
    assert!(!direct::is_d3d12_sample_eligible(&D3D12_RESOURCE_DESC { SampleDesc: DXGI_SAMPLE_DESC { Count: 2, Quality: 0 }, ..base }, 0, Format::Nv12Video, DXGI_FORMAT_NV12, crop));
    assert!(!direct::is_d3d12_sample_eligible(&D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, ..base }, 0, Format::Nv12Video, DXGI_FORMAT_NV12, crop));
    assert!(!direct::is_d3d12_sample_eligible(&D3D12_RESOURCE_DESC { Flags: D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE, ..base }, 0, Format::Nv12Video, DXGI_FORMAT_NV12, crop));
    assert!(!direct::is_d3d12_sample_eligible(&D3D12_RESOURCE_DESC { Flags: D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, ..base }, 0, Format::Nv12Video, DXGI_FORMAT_NV12, crop));
    assert!(!direct::is_d3d12_sample_eligible(&D3D12_RESOURCE_DESC { Flags: D3D12_RESOURCE_FLAG_ALLOW_CROSS_ADAPTER, ..base }, 0, Format::Nv12Video, DXGI_FORMAT_NV12, crop));
    assert!(!direct::is_d3d12_sample_eligible(&D3D12_RESOURCE_DESC { Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ..base }, 0, Format::Nv12Video, DXGI_FORMAT_NV12, crop));
    // Odd coded size or crop exceeding coded resource size.
    assert!(!direct::is_d3d12_sample_eligible(&D3D12_RESOURCE_DESC { Width: 1921, ..base }, 0, Format::Nv12Video, DXGI_FORMAT_NV12, crop));
    assert!(!direct::is_d3d12_sample_eligible(&base, 0, Format::Nv12Video, DXGI_FORMAT_NV12, (0, 16, 1920, 1080)));
}

#[test]
fn player_decode_path_starts_none_and_audio_stays_none() {
    let video = crate::video::Player::file("missing.mp4");
    assert_eq!(video.decode_path(), None);
    let audio = crate::video::Player::audio("missing.mp3");
    assert_eq!(audio.decode_path(), None);
}

#[cfg(feature = "dx12-backend")]
#[test]
fn live_mf_d3d12_open_and_fallback_on_h264_fixtures() {
    use super::super::still::ComGuard;
    use crate::video::{Kind, MediaSource};
    use crate::win_com::mf::MF_SOURCE_READERF_ENDOFSTREAM;

    let _com = ComGuard::enter();
    let Ok(lib) = mf::library() else { return };
    let mut desc = rune_gpu::InstanceDescriptor::new_without_display_handle();
    desc.backends = rune_gpu::Backends::DX12;
    desc.flags &= !rune_gpu::InstanceFlags::VALIDATION_INDIRECT_CALL;
    let instance = rune_gpu::Instance::new(desc);
    let Ok(pick) = rune_gpu::pick::pick(&instance, None, false) else { return };
    let Ok((gpu_dev, gpu_queue)) = rune_core::task::block_on(pick.adapter.request_device(
        &rune_gpu::DeviceDescriptor {
            label: Some("mf-d3d12-probe"),
            required_features: pick.adapter.features() & rune_gpu::backend::free_features(&pick.adapter),
            required_limits: rune_gpu::Limits::downlevel_defaults()
                .using_resolution(pick.adapter.limits())
                .using_alignment(pick.adapter.limits()),
            memory_hints: rune_gpu::MemoryHints::MemoryUsage,
            ..Default::default()
        },
    )) else {
        return;
    };
    let Some(raw_d3d12) = gpu_dev.try_raw_d3d12_device() else { return };
    let Some(raw_queue) = gpu_queue.try_raw_d3d12_queue() else { return };
    // SAFETY: plain query on a live D3D12 device.
    let luid = unsafe { raw_d3d12.GetAdapterLuid() };
    let Ok(dev) = make(raw_d3d12.clone(), luid, 0) else { return };
    let dev = Arc::new(dev);
    eprintln!(
        "mf_d3d12_probe: adapter={:?} mf_supports_d3d12={} supports_p010={}",
        pick.adapter.get_info().name,
        mf_supports_d3d12(),
        dev.supports_p010(),
    );

    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    for rel in ["../rune/tests/fixtures/rgbw.mp4", "../../demo/rune.mp4"] {
        let path = root.join(rel);
        if !path.exists() {
            continue;
        }
        // One DXGI device manager per reader, matching `open_video_reader`.
        let d3d11_mgr = dev.manager(lib).expect("D3D11 DXGI device manager");
        let d3d12_mgr = dev.d3d12_manager(lib).ok();
        let target = mf::Target::from_source(&MediaSource::File(path)).unwrap();
        let source = lib.resolve(&target).unwrap();
        let (mut opened, is_d3d12) = mf::open_gpu_prefer_d3d12(
            lib,
            source,
            Kind::Video,
            d3d12_mgr.as_ref(),
            &d3d11_mgr,
            true,
            false,
            || dev.supports_p010(),
        )
        .unwrap();
        let video = opened.video.unwrap();
        let pic = opened.picture.unwrap();
        let ring = Ring::new(dev.clone(), &pic).unwrap();
        let pool = DirectPool::new();
        let mut decoded_count = 0usize;
        for _ in 0..32 {
            if decoded_count >= 3 {
                break;
            }
            let r = match mf::read(&mut opened.reader, video) {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("mf_d3d12_probe: {rel} is_d3d12={is_d3d12} read_err={e}");
                    break;
                }
            };
            let Some(sample) = r.sample else {
                if r.flags & MF_SOURCE_READERF_ENDOFSTREAM.0 != 0 {
                    break;
                }
                continue;
            };
            if !is_d3d12 {
                decoded_count += 1;
                break;
            }
            match pool.try_wrap(&sample, &dev, ring.fences(), &pic, ring.dxgi_format()) {
                Ok(planes) => {
                    if decoded_count == 0 {
                        eprintln!(
                            "mf_d3d12_probe: {rel} DIRECT size={:?} crop={:?} format={:?}",
                            planes.size, planes.crop, planes.format
                        );
                    }
                    assert_eq!(ring.slot_count(), 0, "direct decode must not allocate ring slots");
                    assert_eq!(pool.retained(), 1);
                    let sync = planes.d3d12_sync.as_ref().unwrap();
                    sync.enqueue_ready_wait(raw_queue).expect("EnqueueResourceReadyWait");
                    sync.note_submitted(raw_queue);
                    drop(sample);
                    drop(planes);
                    assert_eq!(pool.retained(), 0, "dropping DecodedPlanes must release sample");
                    // Submit after `EnqueueResourceRelease` and wait so the release signal retires.
                    let enc = gpu_dev.create_command_encoder(&Default::default());
                    gpu_queue.submit(std::iter::once(enc.finish()));
                    gpu_dev.poll(rune_gpu::PollType::wait_indefinitely()).unwrap();
                    decoded_count += 1;
                }
                Err(reason) => {
                    eprintln!("mf_d3d12_probe: {rel} D3D12 fallback reason={reason}");
                    drop(sample);
                    let refreshed = mf::switch_manager(&mut opened.reader, d3d11_mgr.clone())
                        .expect("switch_manager to D3D11");
                    assert!(refreshed.is_some());
                    decoded_count += 1;
                    break;
                }
            }
        }
        assert!(decoded_count > 0, "{rel} must decode at least one frame");
        drop(opened);
    }
    drop(dev);
    drop(gpu_queue);
    drop(gpu_dev);
}
