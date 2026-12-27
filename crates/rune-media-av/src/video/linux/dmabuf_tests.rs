use super::super::phases::{Event, Item, step};
use super::super::{Control, Kind, MediaSource, Meta, PlayerState};
use super::caps::{
    DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR,
    DRM_FORMAT_NV12, DRM_FORMAT_P010, DRM_FORMAT_XBGR8888, DRM_FORMAT_XRGB8888,
    DmabufFallbackAction, DrmFormatCaps, GstPixelFormat, NegotiatedCaps, PlaneLayout,
    VIDEO_APPSINK_CAPS, build_appsink_caps, classify_dmabuf_fallback, default_plane_layouts,
    parse_drm_format_caps, unpack_video_frame,
};
use super::gpu::{
    PCI_VENDOR_AMD, PCI_VENDOR_INTEL, PCI_VENDOR_NVIDIA, RANK_DEMOTED, RANK_PREFERRED_PRIMARY,
    RANK_PREFERRED_SECONDARY, RenderGpuInfo, prefers_custom_decoder_order, score_decoder_factory,
    sort_decoder_factory_indices,
};
use super::lifecycle::{
    DmabufLifecycle, PrerollPullOutcome, ReadCompletionKind, ReplacementPullQueue,
    classify_read_result, pull_preroll_with_downgrade, replacement_pull_queue,
    should_await_replacement_on_live_downgrade,
};
use super::state::{
    DecodedFrame, LinuxMediaHost, is_playsink_element_name, playbin_flags, run_linux_turn,
};
use crate::native_surface::{ByteFrame, ColorGamut, ColorInfo, Format, Matrix, Transfer};
use std::time::Duration;

fn sample_bytes_frame(w: u32, h: u32) -> DecodedFrame {
    DecodedFrame::Bytes(ByteFrame {
        width: w,
        height: h,
        format: Format::Bgra,
        color: ColorInfo::default(),
        planes: [vec![0x7fu8; (w * h * 4) as usize], Vec::new()],
    })
}

#[cfg(target_os = "linux")]
fn sample_dmabuf_frame(w: u32, h: u32) -> DecodedFrame {
    use crate::native_surface::linux::{
        DRM_FORMAT_ARGB8888 as NS_AR24, DRM_FORMAT_MOD_LINEAR as NS_LINEAR, Dmabuf, DmabufBuffer,
        DmabufPlane,
    };
    use std::os::fd::OwnedFd;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "rune-gst-dmabuf-test-{}-{n}.bin",
        std::process::id()
    ));
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(&path)
        .unwrap();
    let stride = w * 4;
    file.set_len(u64::from(stride) * u64::from(h)).unwrap();
    std::fs::remove_file(&path).unwrap();
    let plane = DmabufPlane { fd: OwnedFd::from(file), offset: 0, stride, modifier: NS_LINEAR };
    let buf = Arc::new(DmabufBuffer::new(plane, [w, h], NS_AR24).unwrap());
    DecodedFrame::Dmabuf(Dmabuf::new(buf))
}

#[cfg(not(target_os = "linux"))]
fn sample_dmabuf_frame(w: u32, h: u32) -> DecodedFrame {
    DecodedFrame::Dmabuf(super::state::StubDmabuf {
        size: [w, h],
        fourcc: DRM_FORMAT_NV12,
        modifier: DRM_FORMAT_MOD_LINEAR,
    })
}

#[test]
fn build_appsink_caps_handles_explicit_modifiers_linear_and_fallbacks() {
    // Empty formats or allow_dmabuf == false (e.g. headless StillDecoder / missing libgstallocators)
    // always return plain system-memory caps.
    assert_eq!(build_appsink_caps(&[], true), VIDEO_APPSINK_CAPS);
    assert_eq!(
        build_appsink_caps(&[(DRM_FORMAT_NV12, DRM_FORMAT_MOD_LINEAR)], false),
        VIDEO_APPSINK_CAPS
    );

    // Entries containing only DRM_FORMAT_MOD_INVALID or unsupported fourccs fall back cleanly.
    let unknown_fourcc = u32::from_le_bytes(*b"AB4H");
    assert_eq!(
        build_appsink_caps(
            &[
                (DRM_FORMAT_NV12, DRM_FORMAT_MOD_INVALID),
                (DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_INVALID),
                (unknown_fourcc, DRM_FORMAT_MOD_LINEAR),
            ],
            true,
        ),
        VIDEO_APPSINK_CAPS
    );

    // Mixed explicit 64-bit tiled + linear modifiers:
    // - Prioritizes NV12 / P010 ahead of RGB formats.
    // - Formats linear as `<FOURCC>` and tiled as `<FOURCC>:0x<16-hex>`.
    // - Strips DRM_FORMAT_MOD_INVALID and duplicates.
    // - Emits DMA_DRM, legacy linear DMABuf, and system-memory fallback in order.
    let intel_y_tiled: u64 = 0x0100_0000_0000_0002;
    let amd_dcc: u64 = 0x0200_0000_1234_5678;
    let caps = build_appsink_caps(
        &[
            (DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR),
            (DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_INVALID),
            (DRM_FORMAT_NV12, intel_y_tiled),
            (DRM_FORMAT_NV12, DRM_FORMAT_MOD_LINEAR),
            (DRM_FORMAT_NV12, intel_y_tiled), // duplicate
            (DRM_FORMAT_P010, amd_dcc),
            (DRM_FORMAT_XBGR8888, DRM_FORMAT_MOD_LINEAR),
        ],
        true,
    );
    assert_eq!(
        caps,
        concat!(
            "video/x-raw(memory:DMABuf),format=(string)DMA_DRM,",
            "drm-format=(string){NV12:0x0100000000000002,NV12,P010:0x0200000012345678,AR24,XB24}; ",
            "video/x-raw(memory:DMABuf),format=(string){NV12,BGRA,RGBx}; ",
            "video/x-raw,format=(string){NV12,BGRA,RGBA}"
        )
    );
    assert!(!caps.contains("00ffffffffffffff"));

    // Tiled-only modifiers (no linear support) omit the legacy linear DMABuf branch so GStreamer
    // cannot negotiate unimportable linear dmabufs.
    let tiled_only = build_appsink_caps(&[(DRM_FORMAT_NV12, intel_y_tiled)], true);
    assert_eq!(
        tiled_only,
        concat!(
            "video/x-raw(memory:DMABuf),format=(string)DMA_DRM,",
            "drm-format=(string){NV12:0x0100000000000002}; ",
            "video/x-raw,format=(string){NV12,BGRA,RGBA}"
        )
    );
}

#[test]
fn parse_drm_format_caps_parses_explicit_and_legacy_and_rejects_invalid() {
    // GStreamer 1.24+ DMA_DRM explicit modifiers (linear omitted and 64-bit hex).
    assert_eq!(
        parse_drm_format_caps("DMA_DRM", Some("NV12")),
        Some(DrmFormatCaps { fourcc: DRM_FORMAT_NV12, modifier: DRM_FORMAT_MOD_LINEAR })
    );
    assert_eq!(
        parse_drm_format_caps("DMA_DRM", Some("NV12:0x0100000000000002")),
        Some(DrmFormatCaps { fourcc: DRM_FORMAT_NV12, modifier: 0x0100_0000_0000_0002 })
    );
    assert_eq!(
        parse_drm_format_caps("DMA_DRM", Some("P010:0X020000000000000A")),
        Some(DrmFormatCaps { fourcc: DRM_FORMAT_P010, modifier: 0x0200_0000_0000_000a })
    );
    assert_eq!(
        parse_drm_format_caps("DMA_DRM", Some("P010_10LE")),
        Some(DrmFormatCaps { fourcc: DRM_FORMAT_P010, modifier: DRM_FORMAT_MOD_LINEAR })
    );
    assert_eq!(
        parse_drm_format_caps("DMA_DRM", Some("AR24")),
        Some(DrmFormatCaps { fourcc: DRM_FORMAT_ARGB8888, modifier: DRM_FORMAT_MOD_LINEAR })
    );
    assert_eq!(
        parse_drm_format_caps("DMA_DRM", Some("XR24:0x0300000000000010")),
        Some(DrmFormatCaps { fourcc: DRM_FORMAT_XRGB8888, modifier: 0x0300_0000_0000_0010 })
    );
    assert_eq!(
        parse_drm_format_caps("DMA_DRM", Some("AB24")),
        Some(DrmFormatCaps { fourcc: DRM_FORMAT_ABGR8888, modifier: DRM_FORMAT_MOD_LINEAR })
    );
    assert_eq!(
        parse_drm_format_caps("DMA_DRM", Some("XB24:0x0000000000000000")),
        Some(DrmFormatCaps { fourcc: DRM_FORMAT_XBGR8888, modifier: DRM_FORMAT_MOD_LINEAR })
    );

    // Legacy linear memory:DMABuf formats (no drm-format field).
    assert_eq!(
        parse_drm_format_caps("NV12", None),
        Some(DrmFormatCaps { fourcc: DRM_FORMAT_NV12, modifier: DRM_FORMAT_MOD_LINEAR })
    );
    assert_eq!(
        parse_drm_format_caps("P010_10LE", None),
        Some(DrmFormatCaps { fourcc: DRM_FORMAT_P010, modifier: DRM_FORMAT_MOD_LINEAR })
    );
    assert_eq!(
        parse_drm_format_caps("BGRA", None),
        Some(DrmFormatCaps { fourcc: DRM_FORMAT_ARGB8888, modifier: DRM_FORMAT_MOD_LINEAR })
    );
    assert_eq!(
        parse_drm_format_caps("ARGB8888", None),
        Some(DrmFormatCaps { fourcc: DRM_FORMAT_ARGB8888, modifier: DRM_FORMAT_MOD_LINEAR })
    );
    assert_eq!(
        parse_drm_format_caps("BGRx", None),
        Some(DrmFormatCaps { fourcc: DRM_FORMAT_XRGB8888, modifier: DRM_FORMAT_MOD_LINEAR })
    );
    assert_eq!(
        parse_drm_format_caps("XRGB8888", None),
        Some(DrmFormatCaps { fourcc: DRM_FORMAT_XRGB8888, modifier: DRM_FORMAT_MOD_LINEAR })
    );
    assert_eq!(
        parse_drm_format_caps("RGBA", None),
        Some(DrmFormatCaps { fourcc: DRM_FORMAT_ABGR8888, modifier: DRM_FORMAT_MOD_LINEAR })
    );
    assert_eq!(
        parse_drm_format_caps("ABGR8888", None),
        Some(DrmFormatCaps { fourcc: DRM_FORMAT_ABGR8888, modifier: DRM_FORMAT_MOD_LINEAR })
    );
    assert_eq!(
        parse_drm_format_caps("RGBx", None),
        Some(DrmFormatCaps { fourcc: DRM_FORMAT_XBGR8888, modifier: DRM_FORMAT_MOD_LINEAR })
    );
    assert_eq!(
        parse_drm_format_caps("XBGR8888", None),
        Some(DrmFormatCaps { fourcc: DRM_FORMAT_XBGR8888, modifier: DRM_FORMAT_MOD_LINEAR })
    );

    // Reject DRM_FORMAT_MOD_INVALID, unknown fourccs, and malformed modifiers cleanly.
    assert_eq!(parse_drm_format_caps("DMA_DRM", Some("NV12:0x00ffffffffffffff")), None);
    assert_eq!(parse_drm_format_caps("DMA_DRM", Some("AR24:0X00FFFFFFFFFFFFFF")), None);
    assert_eq!(parse_drm_format_caps("NV12", Some("NV12:0x00ffffffffffffff")), None);
    assert_eq!(parse_drm_format_caps("DMA_DRM", None), None);
    assert_eq!(parse_drm_format_caps("DMA_DRM", Some("")), None);
    assert_eq!(parse_drm_format_caps("DMA_DRM", Some("I420")), None);
    assert_eq!(parse_drm_format_caps("DMA_DRM", Some("YV12:0x0")), None);
    assert_eq!(parse_drm_format_caps("DMA_DRM", Some("NV12:1234")), None);
    assert_eq!(parse_drm_format_caps("DMA_DRM", Some("NV12:0x")), None);
    assert_eq!(parse_drm_format_caps("DMA_DRM", Some("NV12:0x1234567890abcdef0")), None);
    assert_eq!(parse_drm_format_caps("DMA_DRM", Some("NV12:0x0:extra")), None);
    assert_eq!(parse_drm_format_caps("I420", None), None);
    assert_eq!(parse_drm_format_caps("", None), None);

    // DRM fourccs map cleanly to GstPixelFormat for colorimetry & CPU fallback.
    assert_eq!(GstPixelFormat::from_drm_fourcc(DRM_FORMAT_NV12), Some(GstPixelFormat::Nv12));
    assert_eq!(GstPixelFormat::from_drm_fourcc(DRM_FORMAT_P010), Some(GstPixelFormat::P010));
    assert_eq!(GstPixelFormat::from_drm_fourcc(DRM_FORMAT_ARGB8888), Some(GstPixelFormat::Bgra));
    assert_eq!(GstPixelFormat::from_drm_fourcc(DRM_FORMAT_XRGB8888), Some(GstPixelFormat::Bgrx));
    assert_eq!(GstPixelFormat::from_drm_fourcc(DRM_FORMAT_ABGR8888), Some(GstPixelFormat::Rgba));
    assert_eq!(GstPixelFormat::from_drm_fourcc(DRM_FORMAT_XBGR8888), Some(GstPixelFormat::Rgbx));
    assert_eq!(GstPixelFormat::from_drm_fourcc(0), None);
}

#[test]
fn cpu_fallback_unpacks_p010_bgrx_and_rgbx_cleanly() {
    let bgrx_caps = NegotiatedCaps {
        width: 2,
        height: 1,
        format: GstPixelFormat::Bgrx,
        full_range: true,
        color: ColorInfo::default(),
        frame_duration: None,
    };
    let bgrx_raw = [10u8, 20, 30, 0, 40, 50, 60, 7];
    let frame = unpack_video_frame(&bgrx_caps, &bgrx_raw, &[PlaneLayout { offset: 0, stride: 8 }])
        .unwrap();
    assert_eq!(frame.format, Format::Bgra);
    assert_eq!(frame.planes[0], vec![10, 20, 30, 255, 40, 50, 60, 255]);

    let rgbx_caps = NegotiatedCaps { format: GstPixelFormat::Rgbx, ..bgrx_caps };
    let rgbx_frame =
        unpack_video_frame(&rgbx_caps, &bgrx_raw, &[PlaneLayout { offset: 0, stride: 8 }]).unwrap();
    assert_eq!(rgbx_frame.format, Format::Bgra);
    assert_eq!(rgbx_frame.planes[0], vec![30, 20, 10, 255, 60, 50, 40, 255]);

    let p010_caps = NegotiatedCaps {
        width: 2,
        height: 2,
        format: GstPixelFormat::P010,
        full_range: false,
        color: ColorInfo { matrix: Matrix::Bt2020, transfer: Transfer::Pq, gamut: ColorGamut::Bt2020 },
        frame_duration: None,
    };
    // 2x2 P010: Y = 4 bytes/row * 2 rows = 8 bytes; UV = 4 bytes/row * 1 row = 4 bytes -> 12 bytes.
    let p010_raw = vec![0x40u8, 0x10, 0x80, 0x20, 0xc0, 0x30, 0x00, 0x40, 0x00, 0x80, 0x00, 0x80];
    let (layouts, count) = default_plane_layouts(&p010_caps, p010_raw.len()).unwrap();
    assert_eq!(count, 2);
    let p010 = unpack_video_frame(&p010_caps, &p010_raw, &layouts[..count]).unwrap();
    assert_eq!(p010.format, Format::P010Video);
    assert_eq!(p010.planes[0], p010_raw[..8]);
    assert_eq!(p010.planes[1], p010_raw[8..12]);
}

#[test]
fn score_decoder_factory_matches_hybrid_nvidia_intel_amd_and_software_topologies() {
    // 1. Hybrid Optimus laptop: Intel iGPU (renderD128) + NVIDIA dGPU (renderD129),
    //    Rune renders on NVIDIA.
    let nvidia_dgpu = RenderGpuInfo {
        vendor_id: PCI_VENDOR_NVIDIA,
        render_node: Some("/dev/dri/renderD129".into()),
    };
    assert_eq!(score_decoder_factory("nvh264dec", Some(&nvidia_dgpu)), Some(RANK_PREFERRED_PRIMARY));
    assert_eq!(score_decoder_factory("nvh265dec", Some(&nvidia_dgpu)), Some(RANK_PREFERRED_PRIMARY));
    assert_eq!(score_decoder_factory("nvvp9dec", Some(&nvidia_dgpu)), Some(RANK_PREFERRED_PRIMARY));
    assert_eq!(score_decoder_factory("nvav1dec", Some(&nvidia_dgpu)), Some(RANK_PREFERRED_PRIMARY));
    assert_eq!(
        score_decoder_factory("nvv4l2decoder", Some(&nvidia_dgpu)),
        Some(RANK_PREFERRED_PRIMARY)
    );
    assert_eq!(
        score_decoder_factory("varenderD129h264dec", Some(&nvidia_dgpu)),
        Some(RANK_PREFERRED_SECONDARY)
    );
    assert_eq!(score_decoder_factory("vah264dec", Some(&nvidia_dgpu)), Some(RANK_DEMOTED));
    assert_eq!(score_decoder_factory("vaapih264dec", Some(&nvidia_dgpu)), Some(RANK_DEMOTED));
    assert_eq!(
        score_decoder_factory("varenderD128h264dec", Some(&nvidia_dgpu)),
        Some(RANK_DEMOTED)
    );
    assert_eq!(score_decoder_factory("avdec_h264", Some(&nvidia_dgpu)), None);
    assert_eq!(score_decoder_factory("nvh264enc", Some(&nvidia_dgpu)), None);

    // 2. Hybrid laptop rendering on Intel iGPU (renderD128).
    let intel_igpu = RenderGpuInfo {
        vendor_id: PCI_VENDOR_INTEL,
        render_node: Some("/dev/dri/renderD128".into()),
    };
    assert_eq!(score_decoder_factory("vah264dec", Some(&intel_igpu)), Some(RANK_PREFERRED_PRIMARY));
    assert_eq!(
        score_decoder_factory("varenderD128h265dec", Some(&intel_igpu)),
        Some(RANK_PREFERRED_PRIMARY)
    );
    assert_eq!(
        score_decoder_factory("vaapih264dec", Some(&intel_igpu)),
        Some(RANK_PREFERRED_SECONDARY)
    );
    assert_eq!(score_decoder_factory("nvh264dec", Some(&intel_igpu)), Some(RANK_DEMOTED));
    assert_eq!(
        score_decoder_factory("varenderD129h264dec", Some(&intel_igpu)),
        Some(RANK_DEMOTED)
    );
    assert_eq!(score_decoder_factory("dav1ddec", Some(&intel_igpu)), None);

    // 3. Hybrid laptop rendering on AMD dGPU (renderD129): prefer varenderD129*, demote default
    //    renderD128 iGPU va*dec and NVIDIA nv*dec.
    let amd_dgpu = RenderGpuInfo {
        vendor_id: PCI_VENDOR_AMD,
        render_node: Some("/dev/dri/renderD129".into()),
    };
    assert_eq!(
        score_decoder_factory("varenderD129av1dec", Some(&amd_dgpu)),
        Some(RANK_PREFERRED_PRIMARY)
    );
    assert_eq!(score_decoder_factory("vaav1dec", Some(&amd_dgpu)), Some(RANK_DEMOTED));
    assert_eq!(score_decoder_factory("varenderD128av1dec", Some(&amd_dgpu)), Some(RANK_DEMOTED));
    assert_eq!(score_decoder_factory("nvav1dec", Some(&amd_dgpu)), Some(RANK_DEMOTED));

    // 4. Unknown / software GPU (None or llvmpipe 0x10005): leave all GStreamer ranks untouched.
    let sw_gpu = RenderGpuInfo { vendor_id: 0x10005, render_node: None };
    for factory in ["nvh264dec", "vah264dec", "varenderD129h264dec", "vaapih264dec", "avdec_h264"] {
        assert_eq!(score_decoder_factory(factory, None), None);
        assert_eq!(score_decoder_factory(factory, Some(&sw_gpu)), None);
    }
}

#[derive(Default)]
struct DualPathMockHost {
    running: bool,
    item: Option<Item>,
    meta: Option<Meta>,
    current_time: f64,
    next_frame: Option<(DecodedFrame, f64)>,
    push_error: Option<String>,
    pushed_dmabuf: Vec<u64>,
    pushed_bytes: Vec<u64>,
    stops: usize,
    video_only: bool,
}

impl LinuxMediaHost for DualPathMockHost {
    fn has_worker(&self) -> bool {
        self.running
    }

    fn start_worker(
        &mut self,
        _source: &MediaSource,
        _headers: &[(String, String)],
        _kind: Kind,
        video_only: bool,
        _muted: bool, _volume: f32, _output_device: Option<&str>,
    ) -> Result<(), String> {
        self.running = true;
        self.video_only = video_only;
        Ok(())
    }

    fn stop_worker(&mut self) {
        if self.running {
            self.running = false;
            self.stops += 1;
        }
    }

    fn item(&self) -> Item {
        self.item.clone().unwrap_or(Item::Loading)
    }

    fn meta(&self) -> Option<Meta> {
        self.meta
    }

    fn set_muted(&mut self, _muted: bool) {}
    fn set_volume(&mut self, _volume: f32) {}
    fn seek_to(&mut self, _at: f64, _exact: bool, _rate: f32) {}
    fn set_rate(&mut self, _rate: f32) {}
    fn restart(&mut self, _rate: f32) {}

    fn current_time(&self) -> f64 {
        self.current_time
    }

    fn seeking(&self) -> bool {
        false
    }

    fn ended(&self) -> bool {
        false
    }

    fn note_pulled(&mut self, _now: rune_core::time::Instant) {}

    fn take_frame(&mut self, alloc_id: &mut dyn FnMut() -> u64) -> Option<(DecodedFrame, f64, u64)> {
        self.next_frame.take().map(|(frame, pts)| (frame, pts, alloc_id()))
    }

    fn push_frame(&mut self, frame: DecodedFrame, frame_id: u64) -> Result<(), String> {
        if let Some(err) = self.push_error.clone() {
            return Err(err);
        }
        match frame {
            DecodedFrame::Dmabuf(_) => self.pushed_dmabuf.push(frame_id),
            DecodedFrame::Bytes(_) | DecodedFrame::PooledBytes(_) | DecodedFrame::MappedBytes(_) => self.pushed_bytes.push(frame_id),
        }
        Ok(())
    }
}

#[test]
fn linux_media_host_delivers_dmabuf_and_bytes_tracks_presented_time_and_handles_push_failure() {
    let source = MediaSource::Url("https://example.com/hw.mp4".into());
    let mut ctl = Control { kind: Kind::Video, muted: true, volume: 1.0, ..Control::default() };
    let mut host = DualPathMockHost {
        item: Some(Item::Ready),
        meta: Some(Meta { duration: 10.0, size: Some((1280, 720)), frame: Some(1.0 / 60.0), sound: false }),
        ..DualPathMockHost::default()
    };
    let t0 = rune_core::time::now();

    // Preroll frame arrives as zero-copy Dmabuf at pts 0.0.
    host.next_frame = Some((sample_dmabuf_frame(16, 8), 0.0));
    let active = run_linux_turn(&mut ctl, &source, &[], &mut host, t0, true);
    assert!(!active);
    assert_eq!(ctl.state(), PlayerState::Ready);
    assert_eq!(ctl.presented, Some(0.0));
    assert_eq!(host.pushed_dmabuf, vec![1]);
    assert!(host.pushed_bytes.is_empty());

    // Start playing; frame 2 arrives as Dmabuf at 0.5 s.
    let _eff = step(&mut ctl, Event::Play);
    host.current_time = 0.5;
    host.next_frame = Some((sample_dmabuf_frame(16, 8), 0.5));
    let active = run_linux_turn(&mut ctl, &source, &[], &mut host, t0 + Duration::from_millis(16), true);
    assert!(active);
    assert_eq!(ctl.presented, Some(0.5));
    assert_eq!(host.pushed_dmabuf, vec![1, 2]);

    // Seamless mid-stream fallback to CPU Bytes frame at 1.0 s.
    host.current_time = 1.0;
    host.next_frame = Some((sample_bytes_frame(16, 8), 1.0));
    let active = run_linux_turn(&mut ctl, &source, &[], &mut host, t0 + Duration::from_millis(32), true);
    assert!(active);
    assert_eq!(ctl.presented, Some(1.0));
    assert_eq!(host.pushed_dmabuf, vec![1, 2]);
    assert_eq!(host.pushed_bytes, vec![3]);

    // Surface push error fails the player cleanly and stops the worker.
    host.push_error = Some("dmabuf import failed on render GPU".into());
    host.next_frame = Some((sample_dmabuf_frame(16, 8), 1.5));
    let active = run_linux_turn(&mut ctl, &source, &[], &mut host, t0 + Duration::from_millis(48), true);
    assert!(!active);
    assert!(!host.running);
    assert_eq!(host.stops, 1);
    assert_eq!(ctl.state(), PlayerState::Failed("dmabuf import failed on render GPU".into()));
    assert_eq!(ctl.presented, None, "failed push clears presented time");
}

#[test]
fn dmabuf_fallback_downgrades_invalid_dma_drm_and_nonlinear_buffers_without_cpu_mapping() {
    let tiled_nv12 = DrmFormatCaps { fourcc: DRM_FORMAT_NV12, modifier: 0x0100_0000_0000_0002 };
    let linear_nv12 = DrmFormatCaps { fourcc: DRM_FORMAT_NV12, modifier: DRM_FORMAT_MOD_LINEAR };

    // Invalid/unsupported DMA_DRM (invalid modifier or unknown fourcc -> drm = None) downgrades
    // cleanly to system memory and skips the sample instead of failing playback fatally.
    assert_eq!(
        classify_dmabuf_fallback(true, "DMA_DRM", None),
        DmabufFallbackAction::DowngradeAndSkip
    );

    // Non-linear (tiled/compressed) dmabuf whose extraction failed MUST NEVER be CPU-mapped
    // linearly; it must downgrade appsink caps and skip the sample.
    assert_eq!(
        classify_dmabuf_fallback(true, "DMA_DRM", Some(tiled_nv12)),
        DmabufFallbackAction::DowngradeAndSkip
    );
    assert_eq!(
        classify_dmabuf_fallback(true, "NV12", Some(tiled_nv12)),
        DmabufFallbackAction::DowngradeAndSkip
    );

    // Explicit linear dmabuf and plain system memory may safely fall back to linear CPU unpack.
    assert_eq!(
        classify_dmabuf_fallback(true, "DMA_DRM", Some(linear_nv12)),
        DmabufFallbackAction::CpuMapCurrentSample
    );
    assert_eq!(
        classify_dmabuf_fallback(true, "NV12", Some(linear_nv12)),
        DmabufFallbackAction::CpuMapCurrentSample
    );
    assert_eq!(
        classify_dmabuf_fallback(false, "NV12", None),
        DmabufFallbackAction::CpuMapCurrentSample
    );
}

#[test]
fn dmabuf_lifecycle_quarantines_incomplete_gpu_reads_and_downgrades_on_import_error_or_pressure() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct DropCounter(Arc<AtomicUsize>);
    impl Drop for DropCounter {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    assert_eq!(classify_read_result(&Ok(())), ReadCompletionKind::Completed);
    assert_eq!(
        classify_read_result(&Err("wait for the dmabuf copy: timed out".into())),
        ReadCompletionKind::IncompleteGpuRead
    );
    assert_eq!(
        classify_read_result(&Err(
            "wait for the dmabuf copy: the dmabuf read thread stopped".into()
        )),
        ReadCompletionKind::IncompleteGpuRead
    );
    assert_eq!(
        classify_read_result(&Err("dmabuf modifier 0x1 isn't supported on this GPU device".into())),
        ReadCompletionKind::ImportFailed
    );

    let drops = Arc::new(AtomicUsize::new(0));
    let lc: DmabufLifecycle<DropCounter> = DmabufLifecycle::new();

    // 1. Provably completed GPU read (`Ok(())`) returns the sample immediately without downgrade.
    lc.handle_read_result(DropCounter(Arc::clone(&drops)), &Ok(()));
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    assert_eq!(lc.quarantined_len(), 0);
    assert!(!lc.is_downgrade_requested());

    // 2. The VERY FIRST timed-out / abandoned GPU read immediately requests downgrade to
    //    system-memory caps AND quarantines EVERY incomplete sample without ever dropping or
    //    evicting any while the pipeline is still live.
    const INCOMPLETE_SAMPLES: usize = 20;
    for i in 0..INCOMPLETE_SAMPLES {
        lc.handle_read_result(
            DropCounter(Arc::clone(&drops)),
            &Err("wait for the dmabuf copy: timed out".into()),
        );
        assert!(lc.is_downgrade_requested(), "first incomplete read must request downgrade");
        assert_eq!(drops.load(Ordering::SeqCst), 1, "quarantined sample {i} must stay alive");
        assert_eq!(lc.quarantined_len(), i + 1);
    }

    // 3. Stopping the pipeline (`GST_STATE_NULL`) releases all quarantined samples cleanly, and any
    //    late timeout callback arriving afterward releases immediately.
    lc.mark_pipeline_stopped();
    assert_eq!(lc.quarantined_len(), 0);
    assert_eq!(drops.load(Ordering::SeqCst), 1 + INCOMPLETE_SAMPLES);

    lc.handle_read_result(
        DropCounter(Arc::clone(&drops)),
        &Err("wait for the dmabuf copy: the dmabuf read thread stopped".into()),
    );
    assert_eq!(lc.quarantined_len(), 0);
    assert_eq!(drops.load(Ordering::SeqCst), 2 + INCOMPLETE_SAMPLES);

    // 4. Deferred Vulkan import failure before GPU submit triggers immediate downgrade and drops
    //    the sample immediately.
    let lc2: DmabufLifecycle<DropCounter> = DmabufLifecycle::new();
    let import_drops = Arc::new(AtomicUsize::new(0));
    lc2.handle_read_result(
        DropCounter(Arc::clone(&import_drops)),
        &Err("import dmabuf memory: ERROR_INVALID_EXTERNAL_HANDLE".into()),
    );
    assert!(lc2.is_downgrade_requested());
    assert_eq!(lc2.quarantined_len(), 0);
    assert_eq!(import_drops.load(Ordering::SeqCst), 1);
}

#[test]
fn preroll_retries_after_dmabuf_downgrade_persists_pending_state_and_fails_on_reseek_error() {
    use std::collections::VecDeque;

    struct FakePreroll {
        queue: VecDeque<Option<&'static str>>,
        downgrades: usize,
        saw_downgraded_pull: bool,
    }

    // 1. First preroll sample triggers dmabuf downgrade, retry pulls the replacement CPU frame
    //    and yields Ready(replacement) with awaiting_cpu_replacement cleared.
    let mut state = FakePreroll {
        queue: VecDeque::from([Some("tiled-dmabuf"), Some("cpu-replacement")]),
        downgrades: 0,
        saw_downgraded_pull: false,
    };
    let mut awaiting = false;
    let res = pull_preroll_with_downgrade(
        &mut state,
        &mut awaiting,
        |s, downgraded| {
            if downgraded {
                s.saw_downgraded_pull = true;
            }
            s.queue.pop_front().flatten()
        },
        |_s, sample| {
            if sample == "tiled-dmabuf" { Ok(None) } else { Ok(Some(sample)) }
        },
        |s| {
            s.downgrades += 1;
            Ok(())
        },
        |_s, _downgraded| None,
    );
    assert_eq!(res, PrerollPullOutcome::Ready("cpu-replacement"));
    assert!(!awaiting);
    assert_eq!(state.downgrades, 1);
    assert!(state.saw_downgraded_pull);

    // 2. Multi-iteration persistence:
    //    - Iteration 1: dmabuf downgrade fires, replacement pull times out (None) -> stays
    //      AwaitingRenegotiation with `awaiting == true`.
    //    - Iteration 2 (e.g. a follow-up AsyncDone while still waiting): pull still returns None ->
    //      MUST STILL return AwaitingRenegotiation (NEVER Empty / premature ready!).
    //    - Iteration 3: replacement system-memory frame arrives -> yields Ready(replacement) and
    //      clears `awaiting == false` without re-triggering downgrade!
    let mut pending = FakePreroll {
        queue: VecDeque::from([Some("tiled-dmabuf"), None, None, Some("cpu-replacement")]),
        downgrades: 0,
        saw_downgraded_pull: false,
    };
    let mut awaiting2 = false;
    let turn1 = pull_preroll_with_downgrade(
        &mut pending,
        &mut awaiting2,
        |s, _| s.queue.pop_front().flatten(),
        |_s, sample| if sample == "tiled-dmabuf" { Ok(None) } else { Ok(Some(sample)) },
        |s| {
            s.downgrades += 1;
            Ok(())
        },
        |_s, _downgraded| None,
    );
    assert_eq!(turn1, PrerollPullOutcome::AwaitingRenegotiation);
    assert!(awaiting2, "awaiting_cpu_replacement must persist after timeout");
    assert_eq!(pending.downgrades, 1);

    let turn2 = pull_preroll_with_downgrade(
        &mut pending,
        &mut awaiting2,
        |s, _| s.queue.pop_front().flatten(),
        |_s, sample| if sample == "tiled-dmabuf" { Ok(None) } else { Ok(Some(sample)) },
        |s| {
            s.downgrades += 1;
            Ok(())
        },
        |_s, _downgraded| None,
    );
    assert_eq!(turn2, PrerollPullOutcome::AwaitingRenegotiation);
    assert!(awaiting2, "subsequent empty poll/AsyncDone must not mark ready prematurely");
    assert_eq!(pending.downgrades, 1);

    let turn3 = pull_preroll_with_downgrade(
        &mut pending,
        &mut awaiting2,
        |s, _| s.queue.pop_front().flatten(),
        |_s, sample| if sample == "tiled-dmabuf" { Ok(None) } else { Ok(Some(sample)) },
        |s| {
            s.downgrades += 1;
            Ok(())
        },
        |_s, _downgraded| None,
    );
    assert_eq!(turn3, PrerollPullOutcome::Ready("cpu-replacement"));
    assert!(!awaiting2, "awaiting_cpu_replacement must clear once replacement lands");
    assert_eq!(pending.downgrades, 1);

    // 3. Failed reseek during downgrade fails playback cleanly rather than hanging or marking
    //    ready with a blank frame.
    let mut reseek_fail = FakePreroll {
        queue: VecDeque::from([Some("tiled-dmabuf"), Some("never-pulled")]),
        downgrades: 0,
        saw_downgraded_pull: false,
    };
    let mut awaiting3 = false;
    let res_reseek = pull_preroll_with_downgrade(
        &mut reseek_fail,
        &mut awaiting3,
        |s, _| s.queue.pop_front().flatten(),
        |_s, _| Ok::<Option<&'static str>, String>(None),
        |s| {
            s.downgrades += 1;
            Err("GStreamer failed to renegotiate system-memory video frame".into())
        },
        |_s, _downgraded| None,
    );
    assert_eq!(
        res_reseek,
        PrerollPullOutcome::Error(
            "GStreamer failed to renegotiate system-memory video frame".into()
        )
    );
    assert!(!awaiting3);
    assert_eq!(reseek_fail.downgrades, 1);

    // 4. Fatal bus error during renegotiation retry aborts cleanly.
    let mut failing = FakePreroll {
        queue: VecDeque::from([Some("tiled-dmabuf"), Some("never-read")]),
        downgrades: 0,
        saw_downgraded_pull: false,
    };
    let mut awaiting4 = false;
    let res_bus = pull_preroll_with_downgrade(
        &mut failing,
        &mut awaiting4,
        |s, _| s.queue.pop_front().flatten(),
        |_s, _| Ok::<Option<&'static str>, String>(None),
        |s| {
            s.downgrades += 1;
            Ok(())
        },
        |_s, downgraded| downgraded.then(|| Err("pipeline renegotiation failed".into())),
    );
    assert_eq!(res_bus, PrerollPullOutcome::Error("pipeline renegotiation failed".into()));
    assert!(!awaiting4);
    assert_eq!(failing.downgrades, 1);
}

fn apply_decoder_sort<'a>(names: &[&'a str], gpu: Option<&RenderGpuInfo>) -> Option<Vec<&'a str>> {
    let opts: Vec<Option<&str>> = names.iter().copied().map(Some).collect();
    sort_decoder_factory_indices(&opts, gpu)
        .map(|order| order.into_iter().map(|i| names[i]).collect())
}

#[test]
fn autoplug_sort_orders_candidate_decoders_per_pipeline_preserving_software_fallback_and_stability() {
    // 1. Hybrid NVIDIA dGPU (renderD129): matching nv*dec > matching varenderD129* > software >
    //    mismatched Intel iGPU va*dec, preserving relative order among equal-score factories.
    let nvidia = RenderGpuInfo {
        vendor_id: PCI_VENDOR_NVIDIA,
        render_node: Some("/dev/dri/renderD129".into()),
    };
    assert!(prefers_custom_decoder_order(Some(&nvidia)));
    assert_eq!(
        apply_decoder_sort(
            &[
                "vah264dec",
                "avdec_h264",
                "openh264dec",
                "varenderD129h264dec",
                "nvh264dec",
                "nvh264sldec",
            ],
            Some(&nvidia),
        ),
        Some(vec![
            "nvh264dec",
            "nvh264sldec",
            "varenderD129h264dec",
            "avdec_h264",
            "openh264dec",
            "vah264dec",
        ])
    );

    // Already optimally ordered list returns None (zero-allocation no-op in autoplug-sort).
    assert_eq!(apply_decoder_sort(&["nvh264dec", "avdec_h264", "vah264dec"], Some(&nvidia)), None);

    // Non-video / audio-only candidate list returns None (untouched).
    assert_eq!(apply_decoder_sort(&["opusdec", "avdec_opus"], Some(&nvidia)), None);

    // 2. Hybrid Intel iGPU (renderD128): va*dec > vaapi* > software > nvh264dec / varenderD129*.
    let intel = RenderGpuInfo {
        vendor_id: PCI_VENDOR_INTEL,
        render_node: Some("/dev/dri/renderD128".into()),
    };
    assert_eq!(
        apply_decoder_sort(
            &["nvh264dec", "varenderD129h264dec", "avdec_h264", "vaapih264dec", "vah264dec"],
            Some(&intel),
        ),
        Some(vec!["vah264dec", "vaapih264dec", "avdec_h264", "nvh264dec", "varenderD129h264dec"])
    );

    // 3. Hybrid AMD dGPU (renderD129): varenderD129* > software > default renderD128 va* & nv*.
    let amd = RenderGpuInfo {
        vendor_id: PCI_VENDOR_AMD,
        render_node: Some("/dev/dri/renderD129".into()),
    };
    assert_eq!(
        apply_decoder_sort(
            &["vaav1dec", "nvav1dec", "dav1ddec", "varenderD129av1dec"],
            Some(&amd),
        ),
        Some(vec!["varenderD129av1dec", "dav1ddec", "vaav1dec", "nvav1dec"])
    );

    // 4. Unknown / software GPU: never reorders anything.
    let sw = RenderGpuInfo { vendor_id: 0x10005, render_node: None };
    assert!(!prefers_custom_decoder_order(None));
    assert!(!prefers_custom_decoder_order(Some(&sw)));
    assert_eq!(apply_decoder_sort(&["vah264dec", "nvh264dec", "avdec_h264"], None), None);
    assert_eq!(apply_decoder_sort(&["vah264dec", "nvh264dec", "avdec_h264"], Some(&sw)), None);
}

#[test]
fn active_playback_and_playing_seek_downgrade_use_sample_queue_and_gate_async_done() {
    use std::collections::VecDeque;

    assert_eq!(replacement_pull_queue(false), ReplacementPullQueue::Preroll);
    assert_eq!(replacement_pull_queue(true), ReplacementPullQueue::Sample);
    assert!(should_await_replacement_on_live_downgrade(true));
    assert!(!should_await_replacement_on_live_downgrade(false));

    struct DualQueueSink {
        applied_playing: bool,
        preroll_queue: VecDeque<Option<&'static str>>,
        sample_queue: VecDeque<Option<&'static str>>,
        sample_pulls: usize,
        preroll_pulls: usize,
    }

    // Playing seek downgraded during live pull -> sets awaiting_cpu_replacement = true.
    // An intervening AsyncDone finds sample_queue temporarily empty (None) and MUST stay
    // AwaitingRenegotiation (never clearing seeking prematurely), then a subsequent iteration
    // pulls the replacement CPU frame from the regular sample queue (NOT preroll_queue) and
    // clears awaiting_cpu_replacement cleanly.
    let mut sink = DualQueueSink {
        applied_playing: true,
        preroll_queue: VecDeque::from([Some("stale-preroll-must-not-be-used")]),
        sample_queue: VecDeque::from([None, Some("playing-cpu-replacement")]),
        sample_pulls: 0,
        preroll_pulls: 0,
    };
    let mut awaiting = should_await_replacement_on_live_downgrade(true);
    assert!(awaiting);

    let async_done_turn = pull_preroll_with_downgrade(
        &mut sink,
        &mut awaiting,
        |s, _| match replacement_pull_queue(s.applied_playing) {
            ReplacementPullQueue::Sample => {
                s.sample_pulls += 1;
                s.sample_queue.pop_front().flatten()
            }
            ReplacementPullQueue::Preroll => {
                s.preroll_pulls += 1;
                s.preroll_queue.pop_front().flatten()
            }
        },
        |_s, sample| Ok(Some(sample)),
        |_s| Ok(()),
        |_s, _| None,
    );
    assert_eq!(async_done_turn, PrerollPullOutcome::AwaitingRenegotiation);
    assert!(awaiting, "AsyncDone must not clear seeking before replacement CPU frame lands");
    assert_eq!(sink.preroll_pulls, 0, "playing replacement must pull sample queue, not preroll");
    assert_eq!(sink.sample_pulls, 1);

    let next_turn = pull_preroll_with_downgrade(
        &mut sink,
        &mut awaiting,
        |s, _| match replacement_pull_queue(s.applied_playing) {
            ReplacementPullQueue::Sample => {
                s.sample_pulls += 1;
                s.sample_queue.pop_front().flatten()
            }
            ReplacementPullQueue::Preroll => {
                s.preroll_pulls += 1;
                s.preroll_queue.pop_front().flatten()
            }
        },
        |_s, sample| Ok(Some(sample)),
        |_s| Ok(()),
        |_s, _| None,
    );
    assert_eq!(next_turn, PrerollPullOutcome::Ready("playing-cpu-replacement"));
    assert!(!awaiting, "replacement CPU frame from sample queue clears awaiting_cpu_replacement");
    assert_eq!(sink.preroll_pulls, 0);
    assert_eq!(sink.sample_pulls, 2);
}

#[test]
fn playbin_flags_matrix_matches_kind_headless_and_video_only() {
    assert_eq!(playbin_flags(Kind::Video, false, false), c"video+audio+soft-volume");
    assert_eq!(playbin_flags(Kind::Video, false, true), c"video");
    assert_eq!(playbin_flags(Kind::Video, true, false), c"video");
    assert_eq!(playbin_flags(Kind::Video, true, true), c"video");
    assert_eq!(playbin_flags(Kind::Audio, false, false), c"audio+soft-volume");
    assert_eq!(playbin_flags(Kind::Audio, false, true), c"audio+soft-volume");
    assert_eq!(playbin_flags(Kind::Audio, true, false), c"audio");
    assert_eq!(playbin_flags(Kind::Audio, true, true), c"audio");
}

#[test]
fn playsink_element_name_filter_excludes_only_playsink_children() {
    assert!(is_playsink_element_name("playsink"));
    assert!(is_playsink_element_name("playsink0"));
    assert!(is_playsink_element_name("playsink12"));
    assert!(!is_playsink_element_name(""));
    assert!(!is_playsink_element_name("uridecodebin0"));
    assert!(!is_playsink_element_name("decodebin3-0"));
    assert!(!is_playsink_element_name("streamsynchronizer0"));
    assert!(!is_playsink_element_name("appsink0"));
    assert!(!is_playsink_element_name("not-playsink"));
    assert!(!is_playsink_element_name("playsink_video"));
}

#[test]
fn run_linux_turn_missing_file_starts_worker_without_ui_thread_fs_error() {
    let source = MediaSource::File(std::path::PathBuf::from(
        "/nonexistent/rune_missing_ui_turn_test.mp4",
    ));
    let mut ctl =
        Control { kind: Kind::Video, video_only: true, muted: true, ..Control::default() };
    let mut host = DualPathMockHost::default();
    let active = run_linux_turn(&mut ctl, &source, &[], &mut host, rune_core::time::now(), true);
    assert!(active, "missing-file open stays active while worker resolves off UI thread");
    assert!(host.running);
    assert!(host.video_only);
    assert_eq!(ctl.state(), crate::video::PlayerState::Loading);
}

#[cfg(target_os = "linux")]
#[test]
fn worker_handle_missing_file_fails_asynchronously_via_waker() {
    use std::sync::{Arc, Condvar, Mutex};

    let player = crate::video::Player::video_only(std::path::PathBuf::from(
        "/nonexistent/rune_missing_worker_async_test.mp4",
    ));
    let woken = Arc::new((Mutex::new((false, false)), Condvar::new()));
    let waker_cb = Arc::clone(&woken);
    player.set_waker(Arc::new(move || {
        let (lock, cv) = &*waker_cb;
        lock.lock().unwrap().0 = true;
        cv.notify_all();
    }));
    let window_cb = Arc::clone(&woken);
    let wake = rune_core::live::Wake::new(Arc::new(move || {
        let (lock, cv) = &*window_cb;
        lock.lock().unwrap().1 = true;
        cv.notify_all();
    }));
    crate::lock::lock(&player.shared.wakes).push(Arc::downgrade(&wake));
    let handle = super::pipeline::WorkerHandle::spawn(
        &player.shared,
        player.shared.source.clone(),
        Vec::new(),
        Kind::Video,
        true,
        true,
        1.0, None,
    )
    .expect("WorkerHandle::spawn must not touch FS or dlopen on caller thread");
    let (lock, cv) = &*woken;
    let guard = lock.lock().unwrap();
    let (guard, _) = cv
        .wait_timeout_while(guard, Duration::from_secs(5), |flags| !(flags.0 && flags.1))
        .unwrap();
    assert!(guard.0, "worker must wake Player::set_waker on async missing-file failure");
    assert!(guard.1, "worker must also wake registered windows");
    assert!(
        matches!(player.state(), PlayerState::Failed(msg) if msg.contains("no such file")),
        "expected Failed player state, got {:?}",
        player.state()
    );
    assert!(
        matches!(handle.item(), Item::Failed(msg) if msg.contains("no such file")),
        "expected missing-file failure, got {:?}",
        handle.item()
    );
}
