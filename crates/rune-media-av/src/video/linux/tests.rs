use super::super::phases::{Event, Item, LOAD_PATIENCE, step};
use super::super::{Control, Kind, MediaSource, MediaStream, Meta, PlayerState};
use super::caps::{
    GstPixelFormat, NegotiatedCaps, PlaneLayout, VIDEO_APPSINK_CAPS, default_plane_layouts,
    parse_colorimetry, parse_framerate, unpack_video_frame,
};
use super::state::{
    DecodedFrame, FIRST_FRAME_HOLD_MAX, FirstFrameHold, FirstFrameLatch, GST_CLOCK_TIME_NONE, GST_SECOND, LinuxMediaHost,
    MISSING_GSTREAMER_HINT, PARK_IDLE, UNDRAWN_PAUSE, WorkerDrive,
    WorkerDriveInput, check_first_frame_hold, decide_worker_drive, format_gst_error,
    format_missing_element_error, format_missing_library_error, gst_ns_to_secs, is_start_seek,
    next_due, normalize_duration_ns, percent_encode_file_path, run_linux_turn, sanitize_time,
    secs_to_gst_ns, should_wake_on_video_frame, validate_headers, validate_source_syntax,
    validate_url,
};
use crate::native_surface::{ByteFrame, ColorGamut, ColorInfo, Format, Matrix, Transfer};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

fn sample_bgra_frame(w: u32, h: u32) -> ByteFrame {
    ByteFrame {
        width: w,
        height: h,
        format: Format::Bgra,
        color: ColorInfo::default(),
        planes: [vec![0x80u8; (w * h * 4) as usize], Vec::new()],
    }
}

#[derive(Default)]
struct MockGstHost {
    running: bool,
    start_error: Option<String>,
    item: Option<Item>,
    meta: Option<Meta>,
    muted: bool,
    volume: f32,
    rate: f32,
    current_time: f64,
    seeking: bool,
    ended: bool,
    next_frame: Option<(ByteFrame, f64)>,
    push_error: Option<String>,
    pushed_ids: Vec<u64>,
    seeks: Vec<(f64, bool, f32)>,
    restarts: Vec<f32>,
    rate_changes: Vec<f32>,
    stops: usize,
    starts: usize,
    pulled_notes: usize,
    hold: FirstFrameLatch,
    now: Option<rune_core::time::Instant>,
}

impl MockGstHost {
    fn new() -> Self {
        Self { volume: 1.0, rate: 0.0, ..Self::default() }
    }

    fn queue_frame(&mut self, frame: ByteFrame, pts: f64, now: rune_core::time::Instant) -> bool {
        self.next_frame = Some((frame, pts));
        self.hold.on_frame_queued(now)
    }

    fn submit_frame(&mut self, frame_id: u64) -> bool {
        self.hold.on_frame_submitted(frame_id)
    }
}

impl LinuxMediaHost for MockGstHost {
    fn has_worker(&self) -> bool {
        self.running
    }

    fn start_worker(
        &mut self,
        _source: &MediaSource,
        _headers: &[(String, String)],
        kind: Kind,
        _video_only: bool,
        muted: bool,
        volume: f32,
        _output_device: Option<&str>,
    ) -> Result<(), String> {
        if let Some(err) = self.start_error.clone() {
            return Err(err);
        }
        self.running = true;
        self.starts += 1;
        self.muted = muted;
        self.volume = volume;
        self.hold = FirstFrameLatch::new(kind);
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

    fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
    }

    fn set_volume(&mut self, volume: f32) {
        self.volume = volume;
    }

    fn seek_to(&mut self, at: f64, exact: bool, rate: f32) {
        self.seeks.push((at, exact, rate));
        self.current_time = at;
        self.ended = false;
        self.seeking = true;
        self.hold.on_seek(at, false);
    }

    fn set_rate(&mut self, rate: f32) {
        self.rate = rate;
        self.rate_changes.push(rate);
    }

    fn restart(&mut self, rate: f32) {
        self.restarts.push(rate);
        self.current_time = 0.0;
        self.ended = false;
        self.rate = rate;
        self.hold.on_seek(0.0, true);
    }

    fn current_time(&self) -> f64 {
        self.current_time
    }

    fn seeking(&self) -> bool {
        self.seeking
    }

    fn ended(&self) -> bool {
        self.ended
    }

    fn note_pulled(&mut self, now: rune_core::time::Instant) {
        self.pulled_notes += 1;
        self.now = Some(now);
    }

    fn take_frame(&mut self, alloc_id: &mut dyn FnMut() -> u64) -> Option<(DecodedFrame, f64, u64)> {
        let now = self.now.unwrap_or_else(rune_core::time::now);
        self.next_frame.take().map(|(frame, pts)| {
            let id = alloc_id();
            self.hold.on_frame_taken(id, now);
            (DecodedFrame::Bytes(frame), pts, id)
        })
    }

    fn push_frame(&mut self, _frame: DecodedFrame, frame_id: u64) -> Result<(), String> {
        if let Some(err) = self.push_error.clone() {
            return Err(err);
        }
        self.pushed_ids.push(frame_id);
        Ok(())
    }
}

fn video_control() -> Control {
    Control { kind: Kind::Video, muted: true, volume: 1.0, ..Control::default() }
}

fn audio_control() -> Control {
    Control { kind: Kind::Audio, muted: false, volume: 1.0, ..Control::default() }
}

fn video_meta() -> Meta {
    Meta { duration: 4.0, size: Some((320, 180)), frame: Some(0.25), sound: true }
}

fn audio_meta() -> Meta {
    Meta { duration: 2.0, size: None, frame: None, sound: true }
}

#[test]
fn video_state_transitions_play_pause_seek_step_rate_mute_volume_eos() {
    let source = MediaSource::Url("https://example.com/clip.mp4".into());
    let mut ctl = video_control();
    let mut host = MockGstHost::new();
    let t0 = rune_core::time::now();

    // First turn starts worker and stays Loading.
    let active = run_linux_turn(&mut ctl, &source, &[], &mut host, t0, true);
    assert!(active);
    assert_eq!(host.starts, 1);
    assert_eq!(ctl.state(), PlayerState::Loading);
    assert!(next_due(&ctl, t0).is_some());

    // Preroll completes with first frame at 0.0 s.
    host.item = Some(Item::Ready);
    host.meta = Some(video_meta());
    host.next_frame = Some((sample_bgra_frame(4, 4), 0.0));
    let active = run_linux_turn(&mut ctl, &source, &[], &mut host, t0 + Duration::from_millis(20), true);
    assert!(!active, "paused clip is inactive once preroll lands");
    assert_eq!(ctl.state(), PlayerState::Ready);
    assert_eq!(ctl.duration, Some(4.0));
    assert_eq!(ctl.size, Some((320, 180)));
    assert_eq!(ctl.presented, Some(0.0));
    assert_eq!(host.pushed_ids, vec![1]);
    assert_eq!(next_due(&ctl, t0 + Duration::from_millis(20)), None);

    // Unmute, adjust volume, set rate 1.5x, and play.
    ctl.muted = false;
    ctl.volume = 0.4;
    let _eff = step(&mut ctl, Event::Rate(1.5));
    let _eff = step(&mut ctl, Event::Play);
    let t1 = t0 + Duration::from_millis(40);
    let active = run_linux_turn(&mut ctl, &source, &[], &mut host, t1, true);
    assert!(active);
    assert_eq!(ctl.state(), PlayerState::Playing);
    assert!(!host.muted);
    assert!((host.volume - 0.4).abs() < 1e-6);
    assert!((host.rate - 1.5).abs() < 1e-6);
    assert!(next_due(&ctl, t1).is_some());

    // Deliver a playing frame at 1.25 s.
    host.current_time = 1.25;
    host.next_frame = Some((sample_bgra_frame(4, 4), 1.25));
    let active = run_linux_turn(&mut ctl, &source, &[], &mut host, t1 + Duration::from_millis(16), true);
    assert!(active);
    assert_eq!(ctl.presented, Some(1.25));
    assert!((ctl.time - 1.25).abs() < 1e-6);
    assert_eq!(host.pushed_ids, vec![1, 2]);

    // Pause stops playback rate (sets 0.0).
    let _eff = step(&mut ctl, Event::Pause);
    let active = run_linux_turn(&mut ctl, &source, &[], &mut host, t1 + Duration::from_millis(32), true);
    assert!(!active);
    assert_eq!(ctl.state(), PlayerState::Ready);
    assert_eq!(host.rate, 0.0);

    // Fast (keyframe) seek while paused records exact=false and waits until frame lands.
    let _eff = step(&mut ctl, Event::Seek { to: 2.5, exact: false });
    let active = run_linux_turn(&mut ctl, &source, &[], &mut host, t1 + Duration::from_millis(48), true);
    assert!(active, "paused seek stays active until frame lands");
    assert_eq!(host.seeks.last().copied(), Some((2.5, false, 1.5)));
    assert!(ctl.is_seeking());

    // Seek completes and delivers landed keyframe at 2.25 s.
    host.seeking = false;
    host.current_time = 2.25;
    host.next_frame = Some((sample_bgra_frame(4, 4), 2.25));
    let active = run_linux_turn(&mut ctl, &source, &[], &mut host, t1 + Duration::from_millis(64), true);
    assert!(!active);
    assert!(!ctl.is_seeking());
    assert_eq!(ctl.presented, Some(2.25));
    assert_eq!(host.pushed_ids, vec![1, 2, 3]);

    // Step forward 1 frame (+0.25 s) emits an exact seek to middle of next frame (2.625 s).
    let _eff = step(&mut ctl, Event::Step(1));
    let active = run_linux_turn(&mut ctl, &source, &[], &mut host, t1 + Duration::from_millis(80), true);
    assert!(active);
    let (seek_at, seek_exact, _) = host.seeks.last().copied().unwrap();
    assert!(seek_exact);
    assert!((seek_at - 2.625).abs() < 1e-6, "got {seek_at}");
    host.seeking = false;
    host.current_time = 2.5;
    host.next_frame = Some((sample_bgra_frame(4, 4), 2.5));
    let _active = run_linux_turn(&mut ctl, &source, &[], &mut host, t1 + Duration::from_millis(96), true);
    assert_eq!(ctl.presented, Some(2.5));

    // Resume playback and hit EOS -> Ended.
    let _eff = step(&mut ctl, Event::Play);
    let _active = run_linux_turn(&mut ctl, &source, &[], &mut host, t1 + Duration::from_millis(112), true);
    host.current_time = 4.0;
    host.ended = true;
    let active = run_linux_turn(&mut ctl, &source, &[], &mut host, t1 + Duration::from_millis(128), true);
    assert!(!active);
    assert_eq!(ctl.state(), PlayerState::Ended);

    // Playing again after Ended seeks back to 0.0.
    let _eff = step(&mut ctl, Event::Play);
    let active = run_linux_turn(&mut ctl, &source, &[], &mut host, t1 + Duration::from_millis(144), true);
    assert!(active);
    assert_eq!(ctl.state(), PlayerState::Playing);
    assert_eq!(host.seeks.last().map(|(at, exact, _)| (*at, *exact)), Some((0.0, true)));
}

#[test]
fn looping_restarts_from_zero_on_eos_and_bumps_generation() {
    let source = MediaSource::Url("https://example.com/loop.mp4".into());
    let mut ctl = video_control();
    ctl.looping = true;
    let mut host = MockGstHost::new();
    let t0 = rune_core::time::now();

    let _eff = step(&mut ctl, Event::Play);
    host.item = Some(Item::Ready);
    host.meta = Some(video_meta());
    let _active = run_linux_turn(&mut ctl, &source, &[], &mut host, t0, true);
    let gen_before = ctl.generation;

    host.current_time = 4.0;
    host.ended = true;
    let active = run_linux_turn(&mut ctl, &source, &[], &mut host, t0 + Duration::from_millis(50), true);
    assert!(active);
    assert_eq!(ctl.state(), PlayerState::Playing);
    assert_eq!(ctl.time, 0.0);
    assert_eq!(host.restarts, vec![1.0]);
    assert!(ctl.generation > gen_before);
}

#[test]
fn audio_only_playback_transitions_without_video_frames() {
    let source = MediaSource::Url("https://example.com/cue.wav".into());
    let mut ctl = audio_control();
    let mut host = MockGstHost::new();
    let t0 = rune_core::time::now();

    let _eff = step(&mut ctl, Event::Play);
    host.item = Some(Item::Ready);
    host.meta = Some(audio_meta());
    let active = run_linux_turn(&mut ctl, &source, &[], &mut host, t0, false);
    assert!(active);
    assert_eq!(ctl.state(), PlayerState::Playing);
    assert!(!host.muted, "audio starts unmuted");
    assert_eq!(ctl.size, None);
    assert_eq!(ctl.presented, None);
    assert!(host.pushed_ids.is_empty());

    // Seek audio clip and verify it settles once position approaches target.
    let _eff = step(&mut ctl, Event::Seek { to: 1.0, exact: true });
    let _active = run_linux_turn(&mut ctl, &source, &[], &mut host, t0 + Duration::from_millis(16), false);
    host.seeking = false;
    host.current_time = 1.05;
    let _active = run_linux_turn(&mut ctl, &source, &[], &mut host, t0 + Duration::from_millis(32), false);
    assert!(!ctl.is_seeking());
    assert!((ctl.time - 1.05).abs() < 1e-6);

    // EOS transitions audio to Ended.
    host.current_time = 2.0;
    host.ended = true;
    let active = run_linux_turn(&mut ctl, &source, &[], &mut host, t0 + Duration::from_millis(64), false);
    assert!(!active);
    assert_eq!(ctl.state(), PlayerState::Ended);
}

#[test]
fn missing_library_and_runtime_errors_fail_cleanly_and_stop_worker() {
    let source = MediaSource::Url("https://example.com/clip.mp4".into());
    let mut ctl = video_control();
    let mut host = MockGstHost::new();
    let missing_err = format_missing_library_error("libgstreamer-1.0.so.0", "cannot open shared object file");
    host.start_error = Some(missing_err.clone());
    let t0 = rune_core::time::now();

    let active = run_linux_turn(&mut ctl, &source, &[], &mut host, t0, true);
    assert!(!active);
    assert!(!host.running);
    assert_eq!(ctl.state(), PlayerState::Failed(missing_err));
    assert_eq!(next_due(&ctl, t0), None);

    // Runtime GStreamer bus error tears down the live worker cleanly.
    let mut ctl2 = video_control();
    let mut host2 = MockGstHost::new();
    let _active = run_linux_turn(&mut ctl2, &source, &[], &mut host2, t0, true);
    assert!(host2.running);
    host2.item = Some(Item::Failed("missing codec plugin".into()));
    let active = run_linux_turn(&mut ctl2, &source, &[], &mut host2, t0 + Duration::from_millis(10), true);
    assert!(!active);
    assert!(!host2.running);
    assert_eq!(host2.stops, 1);
    assert_eq!(ctl2.state(), PlayerState::Failed("missing codec plugin".into()));

    // Stuck loading times out after LOAD_PATIENCE and drops the worker.
    let mut ctl3 = video_control();
    let mut host3 = MockGstHost::new();
    let _active = run_linux_turn(&mut ctl3, &source, &[], &mut host3, t0, true);
    let active = run_linux_turn(
        &mut ctl3,
        &source,
        &[],
        &mut host3,
        t0 + LOAD_PATIENCE + Duration::from_secs(1),
        true,
    );
    assert!(!active);
    assert!(!host3.running);
    assert!(matches!(ctl3.state(), PlayerState::Failed(_)));
}

#[test]
fn caps_format_framerate_and_colorimetry_negotiation() {
    assert!(VIDEO_APPSINK_CAPS.contains("NV12"));
    assert!(VIDEO_APPSINK_CAPS.contains("BGRA"));
    assert!(VIDEO_APPSINK_CAPS.contains("RGBA"));

    assert_eq!(GstPixelFormat::parse("NV12"), Some(GstPixelFormat::Nv12));
    assert_eq!(GstPixelFormat::parse("BGRA"), Some(GstPixelFormat::Bgra));
    assert_eq!(GstPixelFormat::parse("RGBA"), Some(GstPixelFormat::Rgba));
    assert_eq!(GstPixelFormat::parse("I420"), None);
    assert_eq!(GstPixelFormat::parse(""), None);

    assert!((parse_framerate(30, 1).unwrap() - (1.0 / 30.0)).abs() < 1e-12);
    assert!((parse_framerate(60_000, 1001).unwrap() - (1001.0 / 60_000.0)).abs() < 1e-12);
    assert_eq!(parse_framerate(0, 1), None);
    assert_eq!(parse_framerate(30, 0), None);
    assert_eq!(parse_framerate(-24, 1), None);

    // Preset colorimetry strings.
    let (full, bt601) = parse_colorimetry(Some("bt601"), GstPixelFormat::Nv12);
    assert!(!full);
    assert_eq!(bt601, ColorInfo { matrix: Matrix::Bt601, transfer: Transfer::Bt709, gamut: ColorGamut::Srgb });

    let (full, bt709) = parse_colorimetry(Some("bt709"), GstPixelFormat::Nv12);
    assert!(!full);
    assert_eq!(bt709, ColorInfo { matrix: Matrix::Bt709, transfer: Transfer::Bt709, gamut: ColorGamut::Srgb });

    let (full, bt2020) = parse_colorimetry(Some("bt2020"), GstPixelFormat::Nv12);
    assert!(!full);
    assert_eq!(bt2020, ColorInfo { matrix: Matrix::Bt2020, transfer: Transfer::Bt709, gamut: ColorGamut::Bt2020 });

    let (full, srgb) = parse_colorimetry(Some("sRGB"), GstPixelFormat::Bgra);
    assert!(full);
    assert_eq!(srgb, ColorInfo::default());

    // Numeric 4-tuple `<range>:<matrix>:<transfer>:<primaries>`.
    let (full, pq) = parse_colorimetry(Some("2:6:14:7"), GstPixelFormat::Nv12);
    assert!(!full);
    assert_eq!(pq, ColorInfo { matrix: Matrix::Bt2020, transfer: Transfer::Pq, gamut: ColorGamut::Bt2020 });

    let (full, hlg) = parse_colorimetry(Some("2:6:16:7"), GstPixelFormat::Nv12);
    assert!(!full);
    assert_eq!(hlg, ColorInfo { matrix: Matrix::Bt2020, transfer: Transfer::Hlg, gamut: ColorGamut::Bt2020 });

    let (full, p3) = parse_colorimetry(Some("1:3:6:12"), GstPixelFormat::Nv12);
    assert!(full);
    assert_eq!(p3, ColorInfo { matrix: Matrix::Bt709, transfer: Transfer::Srgb, gamut: ColorGamut::DisplayP3 });

    // Missing / unrecognized colorimetry falls back cleanly per format.
    let (full, def_nv12) = parse_colorimetry(None, GstPixelFormat::Nv12);
    assert!(!full);
    assert_eq!(def_nv12.matrix, Matrix::Bt709);
    let (full, def_bgra) = parse_colorimetry(Some("bogus"), GstPixelFormat::Bgra);
    assert!(full);
    assert_eq!(def_bgra, ColorInfo::default());
}

#[test]
fn unpack_bgra_rgba_and_nv12_frames_with_strides_and_odd_fallback() {
    // 1. Strided RGBA -> BGRA swizzle.
    let rgba_caps = NegotiatedCaps {
        width: 2,
        height: 2,
        format: GstPixelFormat::Rgba,
        full_range: true,
        color: ColorInfo::default(),
        frame_duration: Some(1.0 / 30.0),
    };
    // Row stride = 12 bytes (8 pixel bytes + 4 padding bytes), starting at offset 4.
    let mut raw = vec![0xEEu8; 4];
    // Row 0: [R=10, G=20, B=30, A=255], [R=40, G=50, B=60, A=128], + 4 pad
    raw.extend_from_slice(&[10, 20, 30, 255, 40, 50, 60, 128, 0, 0, 0, 0]);
    // Row 1: [R=1, G=2, B=3, A=4], [R=5, G=6, B=7, A=8], + 4 pad
    raw.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8, 0, 0, 0, 0]);
    let frame = unpack_video_frame(&rgba_caps, &raw, &[PlaneLayout { offset: 4, stride: 12 }]).unwrap();
    assert_eq!(frame.format, Format::Bgra);
    assert_eq!(frame.width, 2);
    assert_eq!(frame.height, 2);
    assert_eq!(
        frame.planes[0],
        vec![30, 20, 10, 255, 60, 50, 40, 128, 3, 2, 1, 4, 7, 6, 5, 8]
    );
    assert!(frame.planes[1].is_empty());

    // 2. Even NV12 with GStreamer 4-byte-aligned stride (width=2 -> stride=4).
    let nv12_caps = NegotiatedCaps {
        width: 2,
        height: 2,
        format: GstPixelFormat::Nv12,
        full_range: false,
        color: ColorInfo { matrix: Matrix::Bt709, transfer: Transfer::Bt709, gamut: ColorGamut::Srgb },
        frame_duration: None,
    };
    // Aligned: Y stride 4 * 2 rows = 8 bytes, UV stride 4 * 1 row = 4 bytes -> 12 bytes total.
    let aligned_buf = vec![
        16, 235, 0, 0, // Y row 0
        100, 150, 0, 0, // Y row 1
        128, 128, 0, 0, // UV row 0
    ];
    let (layouts, count) = default_plane_layouts(&nv12_caps, aligned_buf.len()).unwrap();
    assert_eq!(count, 2);
    assert_eq!(layouts[0], PlaneLayout { offset: 0, stride: 4 });
    assert_eq!(layouts[1], PlaneLayout { offset: 8, stride: 4 });
    let nv12 = unpack_video_frame(&nv12_caps, &aligned_buf, &layouts[..count]).unwrap();
    assert_eq!(nv12.format, Format::Nv12Video);
    assert_eq!(nv12.planes[0], vec![16, 235, 100, 150]);
    assert_eq!(nv12.planes[1], vec![128, 128]);

    // 3. Tight NV12 (no 4-byte padding) falls back cleanly.
    let tight_buf = vec![16, 235, 100, 150, 128, 128];
    let (tight_layouts, count) = default_plane_layouts(&nv12_caps, tight_buf.len()).unwrap();
    assert_eq!(tight_layouts[0], PlaneLayout { offset: 0, stride: 2 });
    assert_eq!(tight_layouts[1], PlaneLayout { offset: 4, stride: 2 });
    let nv12_tight = unpack_video_frame(&nv12_caps, &tight_buf, &tight_layouts[..count]).unwrap();
    assert_eq!(nv12_tight.planes[0], vec![16, 235, 100, 150]);
    assert_eq!(nv12_tight.planes[1], vec![128, 128]);

    // 4. Full-range NV12 maps to Nv12Full.
    let full_caps = NegotiatedCaps { full_range: true, ..nv12_caps };
    let nv12_full = unpack_video_frame(&full_caps, &tight_buf, &tight_layouts[..count]).unwrap();
    assert_eq!(nv12_full.format, Format::Nv12Full);

    // 5. Odd-dimension NV12 converts to BGRA so NativeSurface accepts exact dimensions.
    let odd_caps = NegotiatedCaps { width: 3, height: 3, ..nv12_caps };
    // Aligned stride 4: Y=4*4=16 (offset 0), UV=4*2=8 (offset 16) -> 24 bytes.
    let mut odd_buf = vec![235u8; 16];
    odd_buf.extend_from_slice(&[128u8; 8]);
    let (odd_layouts, count) = default_plane_layouts(&odd_caps, odd_buf.len()).unwrap();
    let odd_frame = unpack_video_frame(&odd_caps, &odd_buf, &odd_layouts[..count]).unwrap();
    assert_eq!(odd_frame.format, Format::Bgra);
    assert_eq!(odd_frame.width, 3);
    assert_eq!(odd_frame.height, 3);
    assert_eq!(odd_frame.planes[0].len(), 3 * 3 * 4);
    assert_eq!(odd_frame.color.transfer, Transfer::Bt709);
    assert_eq!(odd_frame.color.gamut, ColorGamut::Srgb);
    // White limited-range luma (Y=235, Cb=128, Cr=128) -> ~255,255,255,255.
    assert_eq!(&odd_frame.planes[0][..4], &[255, 255, 255, 255]);

    let odd_hdr_caps = NegotiatedCaps {
        color: ColorInfo { matrix: Matrix::Bt2020, transfer: Transfer::Pq, gamut: ColorGamut::Bt2020 },
        ..odd_caps
    };
    let odd_hdr_frame = unpack_video_frame(&odd_hdr_caps, &odd_buf, &odd_layouts[..count]).unwrap();
    assert_eq!(odd_hdr_frame.format, Format::Bgra);
    assert_eq!(odd_hdr_frame.color.transfer, Transfer::Pq);
    assert_eq!(odd_hdr_frame.color.gamut, ColorGamut::Bt2020);

    // 6. Bounds checks reject zero, oversized, truncated, and bad-stride buffers.
    let zero_caps = NegotiatedCaps { width: 0, ..rgba_caps };
    assert!(unpack_video_frame(&zero_caps, &raw, &[PlaneLayout { offset: 0, stride: 4 }]).is_err());
    let huge_caps = NegotiatedCaps { width: 20_000, ..rgba_caps };
    assert!(unpack_video_frame(&huge_caps, &raw, &[PlaneLayout { offset: 0, stride: 80_000 }]).is_err());
    assert!(unpack_video_frame(&rgba_caps, &[0u8; 4], &[PlaneLayout { offset: 0, stride: 8 }]).is_err());
    assert!(unpack_video_frame(&rgba_caps, &raw, &[PlaneLayout { offset: 0, stride: 4 }]).is_err());
}

#[test]
fn source_validation_uri_encoding_and_diagnostics() {
    assert!(validate_url("https://example.com/clip.mp4").is_ok());
    assert!(validate_url("http://127.0.0.1:8080/live.webm").is_ok());
    assert_eq!(validate_url("file:///tmp/a.mp4").unwrap(), "file:///tmp/a.mp4");
    assert_eq!(validate_url("file://localhost/tmp/a.mp4").unwrap(), "file:///tmp/a.mp4");
    assert!(validate_url("file://example.com/share/a.mp4").is_err());
    assert!(validate_url("").is_err());
    assert!(validate_url("clip.mp4").is_err());
    assert!(validate_url("javascript:alert(1)").is_err());
    assert!(validate_url("https://example.com/a\r\nb").is_err());

    assert_eq!(
        percent_encode_file_path("/tmp/my clip #1%20.mp4"),
        "file:///tmp/my%20clip%20%231%2520.mp4"
    );

    assert!(validate_headers(&[("Authorization".into(), "Bearer tok".into())]).is_ok());
    let bad_val = validate_headers(&[("Authorization".into(), "Bearer secret\r\nX-Evil: 1".into())])
        .unwrap_err();
    assert!(!bad_val.contains("secret"), "header values must never leak in error messages: {bad_val}");
    assert!(validate_headers(&[("Bad:Name".into(), "ok".into())]).is_err());

    assert!(validate_source_syntax(&MediaSource::File(PathBuf::from("clip.mp4")), &[]).is_ok());
    assert!(validate_source_syntax(&MediaSource::File(PathBuf::from("   ")), &[]).is_err());
    let empty_stream = MediaStream::from_bytes(Arc::from(Vec::new()), "video/mp4", "mp4");
    assert!(validate_source_syntax(&MediaSource::Stream(empty_stream), &[]).is_err());
    let ok_stream = MediaStream::from_bytes(Arc::from(vec![0u8; 16]), "video/mp4", "mp4");
    assert!(validate_source_syntax(&MediaSource::Stream(ok_stream), &[]).is_ok());

    assert_eq!(secs_to_gst_ns(-5.0), 0);
    assert_eq!(secs_to_gst_ns(f64::NAN), 0);
    assert_eq!(secs_to_gst_ns(1.5), 1_500_000_000);
    assert_eq!(gst_ns_to_secs(GST_CLOCK_TIME_NONE), None);
    assert_eq!(gst_ns_to_secs(2 * GST_SECOND), Some(2.0));
    assert_eq!(sanitize_time(f64::NAN), 0.0);
    assert_eq!(sanitize_time(-1.0), 0.0);
    assert_eq!(sanitize_time(3.5), 3.5);
    assert_eq!(normalize_duration_ns(Some(5 * GST_SECOND as i64)), 5.0);
    assert!(normalize_duration_ns(None).is_infinite());
    assert!(normalize_duration_ns(Some(0)).is_infinite());

    let missing_lib = format_missing_library_error("libgstreamer-1.0.so.0", "not found");
    assert!(missing_lib.contains("libgstreamer-1.0.so.0"));
    assert!(missing_lib.contains(MISSING_GSTREAMER_HINT));

    let missing_el = format_missing_element_error("playbin3");
    assert!(missing_el.contains("playbin3"));
    assert!(missing_el.contains(MISSING_GSTREAMER_HINT));

    let codec_err = format_gst_error("Your GStreamer installation is missing a plug-in.", Some("missing plugin h264"));
    assert!(codec_err.contains("missing GStreamer codec plugin"));
    assert_eq!(format_gst_error("network timeout", Some("souphttpsrc.c:123")), "network timeout");
}

#[cfg(target_os = "linux")]
#[test]
fn dlopen_missing_gstreamer_library_returns_diagnostic_error() {
    let err = super::abi::dlopen_library(c"lib__rune_nonexistent_gst_test_30__.so.0").unwrap_err();
    assert!(err.contains("lib__rune_nonexistent_gst_test_30__.so.0"), "{err}");
    assert!(err.contains(MISSING_GSTREAMER_HINT), "{err}");
}

fn base_drive_input(now: rune_core::time::Instant) -> WorkerDriveInput {
    WorkerDriveInput {
        kind: Kind::Video,
        want_playing: false,
        has_pending_seek: false,
        seeking: false,
        eos: false,
        want_muted: false,
        has_audio: true,
        is_parked: false,
        applied_playing: false,
        paused_since: None,
        last_pulled_at: now,
        now,
    }
}

#[test]
fn paused_video_waits_3s_then_parks_to_null_waits_forever_and_unparks_on_resume_or_seek() {
    let t0 = rune_core::time::now();
    let mut input = base_drive_input(t0);
    input.paused_since = Some(t0);

    // Within 3 s grace window: single bounded wait for the remaining duration.
    assert_eq!(
        decide_worker_drive(input),
        WorkerDrive::WaitBeforePark { remaining: PARK_IDLE, undrawn: false }
    );
    input.now = t0 + Duration::from_secs(1);
    assert_eq!(
        decide_worker_drive(input),
        WorkerDrive::WaitBeforePark { remaining: Duration::from_secs(2), undrawn: false }
    );

    // At 3 s elapsed: tear down pipeline to GST_STATE_NULL.
    input.now = t0 + PARK_IDLE;
    assert_eq!(decide_worker_drive(input), WorkerDrive::ParkToNull);

    // Once parked and paused: block indefinitely on condvar (0 wakeups/s).
    input.is_parked = true;
    input.now = t0 + Duration::from_secs(60);
    assert_eq!(decide_worker_drive(input), WorkerDrive::WaitParkedForever);

    // Mute/volume edits while paused & parked must stay parked without rebuilding.
    input.want_muted = true;
    assert_eq!(decide_worker_drive(input), WorkerDrive::WaitParkedForever);

    // Resume (play) while drawn -> Unpark to rebuild and seek to parked position.
    input.want_playing = true;
    input.last_pulled_at = input.now;
    assert_eq!(decide_worker_drive(input), WorkerDrive::Unpark);

    // Seeking while paused & parked -> Unpark cleanly even while paused.
    input.want_playing = false;
    input.has_pending_seek = true;
    assert_eq!(decide_worker_drive(input), WorkerDrive::Unpark);

    // User pausing an actively playing clip pauses pipeline with undrawn = false first.
    let mut user_pause = base_drive_input(t0);
    user_pause.want_playing = false;
    user_pause.applied_playing = true;
    assert_eq!(
        decide_worker_drive(user_pause),
        WorkerDrive::PausePipeline { undrawn: false }
    );
}

#[test]
fn muted_and_silent_undrawn_video_pauses_parks_and_resumes_when_pulled() {
    let t0 = rune_core::time::now();
    for (want_muted, has_audio) in [(true, true), (false, false)] {
        let mut input = base_drive_input(t0);
        input.want_playing = true;
        input.applied_playing = true;
        input.want_muted = want_muted;
        input.has_audio = has_audio;
        input.last_pulled_at = t0;

        // Within 250 ms draw window: normal playback + unpack.
        input.now = t0 + UNDRAWN_PAUSE;
        assert_eq!(decide_worker_drive(input), WorkerDrive::PlayUnpack);

        // Beyond 250 ms without pull(): auto-pause the pipeline.
        let t_pause = t0 + UNDRAWN_PAUSE + Duration::from_millis(1);
        input.now = t_pause;
        assert_eq!(
            decide_worker_drive(input),
            WorkerDrive::PausePipeline { undrawn: true }
        );

        // Once paused while still undrawn: single 3 s countdown, then park to Null, then wait forever.
        input.applied_playing = false;
        input.paused_since = Some(t_pause);
        assert_eq!(
            decide_worker_drive(input),
            WorkerDrive::WaitBeforePark { remaining: PARK_IDLE, undrawn: true }
        );

        input.now = t_pause + PARK_IDLE;
        assert_eq!(decide_worker_drive(input), WorkerDrive::ParkToNull);

        input.is_parked = true;
        input.now = t_pause + Duration::from_secs(30);
        assert_eq!(decide_worker_drive(input), WorkerDrive::WaitParkedForever);

        // When pull() pokes note_pulled(), the parked video unparks and resumes seamlessly.
        input.last_pulled_at = input.now;
        assert_eq!(decide_worker_drive(input), WorkerDrive::Unpark);

        // If pulled before the 3 s park elapsed, it resumes directly from Paused without rebuild.
        input.is_parked = false;
        assert_eq!(decide_worker_drive(input), WorkerDrive::PlayUnpack);
    }
}

#[test]
fn unmuted_audible_undrawn_video_drops_samples_and_audio_never_auto_pauses() {
    let t0 = rune_core::time::now();

    // Unmuted video with audio playing while undrawn: keep audio playing, drop video samples
    // without unpack() or wake_windows().
    let mut video = base_drive_input(t0);
    video.want_playing = true;
    video.applied_playing = true;
    video.want_muted = false;
    video.has_audio = true;
    video.last_pulled_at = t0;
    video.now = t0 + UNDRAWN_PAUSE + Duration::from_millis(50);
    assert_eq!(decide_worker_drive(video), WorkerDrive::PlayDropVideo);

    // Once EOS is reached while undrawn, pause instead of spinning on appsink.
    video.eos = true;
    assert_eq!(
        decide_worker_drive(video),
        WorkerDrive::PausePipeline { undrawn: false }
    );

    // Audio-only clips have no surface and never pull(), so they must keep playing even muted.
    let mut audio = base_drive_input(t0);
    audio.kind = Kind::Audio;
    audio.want_playing = true;
    audio.applied_playing = true;
    audio.want_muted = true;
    audio.last_pulled_at = t0;
    audio.now = t0 + Duration::from_secs(10);
    assert_eq!(decide_worker_drive(audio), WorkerDrive::PlayAudio);
}

#[test]
fn redundant_window_wake_suppressed_when_frame_already_queued_or_undrawn() {
    // Fresh frame when drawn and queue was empty -> wake UI.
    assert!(should_wake_on_video_frame(false, false, false, false));
    // Queue already holds an unconsumed latest_frame -> do NOT re-wake windows.
    assert!(!should_wake_on_video_frame(true, false, false, false));
    // Undrawn video -> do NOT wake windows for routine frames.
    assert!(!should_wake_on_video_frame(false, true, false, false));
    // Metadata change or seek completion still wakes UI even if a frame was queued.
    assert!(should_wake_on_video_frame(true, false, true, false));
    assert!(should_wake_on_video_frame(true, false, false, true));
}

#[test]
fn hold_first_frame_preserves_pts0_at_start_and_loop_restart_with_bounded_timeout() {
    let t0 = rune_core::time::now();

    assert!(is_start_seek(0.0, false));
    assert!(is_start_seek(0.0005, false));
    assert!(is_start_seek(2.5, true));
    assert!(!is_start_seek(1.5, false));

    // Not armed or frame not yet stored -> inactive.
    assert_eq!(
        check_first_frame_hold(false, Some(t0), true, t0),
        FirstFrameHold::Inactive
    );
    assert_eq!(
        check_first_frame_hold(true, None, true, t0),
        FirstFrameHold::Inactive
    );

    // Armed and pts == 0 frame stored -> holds until consumed by take_frame().
    assert_eq!(
        check_first_frame_hold(true, Some(t0), true, t0 + Duration::from_millis(100)),
        FirstFrameHold::Hold(FIRST_FRAME_HOLD_MAX - Duration::from_millis(100))
    );

    // Once take_frame() pops latest_frame -> immediately inactive.
    assert_eq!(
        check_first_frame_hold(true, Some(t0), false, t0 + Duration::from_millis(16)),
        FirstFrameHold::Inactive
    );

    // If UI never consumes within FIRST_FRAME_HOLD_MAX -> expires cleanly without deadlock.
    assert_eq!(
        check_first_frame_hold(true, Some(t0), true, t0 + FIRST_FRAME_HOLD_MAX),
        FirstFrameHold::Expired
    );
}

#[test]
fn run_linux_turn_notes_pulled_only_for_video_pull_not_drive() {
    let source = MediaSource::Url("https://example.com/clip.mp4".into());
    let mut ctl = video_control();
    let mut host = MockGstHost::new();
    let t0 = rune_core::time::now();

    // drive() (push_video = false) must NOT mark the video as drawn.
    let _ = run_linux_turn(&mut ctl, &source, &[], &mut host, t0, false);
    assert_eq!(host.pulled_notes, 0);

    // pull() (push_video = true) marks the video as drawn every turn.
    let _ = run_linux_turn(&mut ctl, &source, &[], &mut host, t0 + Duration::from_millis(16), true);
    assert_eq!(host.pulled_notes, 1);

    // Audio clips never call note_pulled even if push_video were true.
    let mut audio_ctl = audio_control();
    let mut audio_host = MockGstHost::new();
    let _ = run_linux_turn(&mut audio_ctl, &source, &[], &mut audio_host, t0, true);
    assert_eq!(audio_host.pulled_notes, 0);
}

#[test]
fn hold_first_frame_expiry_into_muted_undrawn_wait_sets_undrawn_and_wakes_on_pull() {
    let t0 = rune_core::time::now();

    // Off-screen muted video started playing right away: hold_first_frame holds frame 0 in Paused
    // (`applied_playing == false`, `paused_since == Some(t0)`) until FIRST_FRAME_HOLD_MAX expires.
    let t_expire = t0 + FIRST_FRAME_HOLD_MAX;
    assert_eq!(
        check_first_frame_hold(true, Some(t0), true, t_expire),
        FirstFrameHold::Expired
    );

    // Immediately after hold expiry, `now - last_pulled_at == 500 ms > UNDRAWN_PAUSE`, yet
    // `applied_playing` is STILL false (never entered Playing). `decide_worker_drive` MUST return
    // `WaitBeforePark { undrawn: true }` so the worker sets `undrawn_suppressed = true` before
    // sleeping and wakes immediately when the video returns onscreen.
    let mut input = base_drive_input(t_expire);
    input.want_playing = true;
    input.want_muted = true;
    input.applied_playing = false;
    input.paused_since = Some(t0);
    input.last_pulled_at = t0;
    assert_eq!(
        decide_worker_drive(input),
        WorkerDrive::WaitBeforePark {
            remaining: PARK_IDLE - FIRST_FRAME_HOLD_MAX,
            undrawn: true,
        }
    );

    // Returning onscreen calls note_pulled(t_return), immediately switching back to PlayUnpack.
    let t_return = t_expire + Duration::from_millis(100);
    input.now = t_return;
    input.last_pulled_at = t_return;
    assert_eq!(decide_worker_drive(input), WorkerDrive::PlayUnpack);
}

#[test]
fn hold_first_frame_stays_held_after_take_frame_until_gpu_submit_clears_it() {
    let t0 = rune_core::time::now();
    // Phase 1: frame 0 queued in latest_frame (awaiting take_frame).
    let latest_queued = true;
    let held_frame_id: Option<u64> = None;
    assert_eq!(
        check_first_frame_hold(
            true,
            Some(t0),
            latest_queued || held_frame_id.is_some(),
            t0 + Duration::from_millis(16),
        ),
        FirstFrameHold::Hold(FIRST_FRAME_HOLD_MAX - Duration::from_millis(16))
    );

    // Phase 2: take_frame popped latest_frame and pushed frame_id = 1 to NativeSurface while an
    // async SurfaceRenderer is still compiling shaders: hold MUST stay active so frame 1/2 cannot
    // overwrite frame 0 before SurfaceRenderer::submit draws it.
    let latest_queued = false;
    let held_frame_id = Some(1u64);
    assert_eq!(
        check_first_frame_hold(
            true,
            Some(t0),
            latest_queued || held_frame_id.is_some(),
            t0 + Duration::from_millis(80),
        ),
        FirstFrameHold::Hold(FIRST_FRAME_HOLD_MAX - Duration::from_millis(80))
    );

    // Phase 3: SurfaceRenderer::submit submits frame_id = 1, clearing hold_first_frame + held_frame_id.
    assert_eq!(
        check_first_frame_hold(false, None, false, t0 + Duration::from_millis(90)),
        FirstFrameHold::Inactive
    );
}

#[test]
fn linux_pts0_frame_preserved_across_initial_start_and_loop_restart() {
    let source = MediaSource::Url("https://example.com/loop.mp4".into());
    let mut ctl = video_control();
    ctl.looping = true;
    let _ = step(&mut ctl, Event::Play);
    let mut host = MockGstHost::new();
    let t0 = rune_core::time::now();

    // Turn 1: worker starts -> FirstFrameLatch::new(Kind::Video) arms automatically; inactive until preroll arrives.
    assert!(run_linux_turn(&mut ctl, &source, &[], &mut host, t0, true));
    assert_eq!(ctl.presented, None);
    assert!(host.pushed_ids.is_empty());
    assert_eq!(host.hold.poll(false, t0), FirstFrameHold::Inactive);

    // Initial start preroll queues pts == 0 -> latch enters Hold until take_frame + GPU submit.
    let t_hold = t0 + Duration::from_millis(10);
    host.item = Some(Item::Ready);
    host.meta = Some(video_meta());
    host.current_time = 0.0;
    assert!(host.queue_frame(sample_bgra_frame(4, 4), 0.0, t_hold));
    assert_eq!(
        host.hold.poll(host.next_frame.is_some(), t_hold + Duration::from_millis(16)),
        FirstFrameHold::Hold(FIRST_FRAME_HOLD_MAX - Duration::from_millis(16))
    );

    // Turn 2: take_frame pops pts == 0 (frame_id = 1); latch MUST stay held until GPU submit.
    let t1 = t_hold + Duration::from_millis(20);
    assert!(run_linux_turn(&mut ctl, &source, &[], &mut host, t1, true));
    assert_eq!(ctl.state(), PlayerState::Playing);
    assert_eq!(ctl.presented, Some(0.0));
    assert_eq!(host.pushed_ids, vec![1]);
    assert!(host.hold.is_awaiting_present(host.next_frame.is_some()));
    assert_eq!(
        host.hold.poll(host.next_frame.is_some(), t1 + Duration::from_millis(16)),
        FirstFrameHold::Hold(FIRST_FRAME_HOLD_MAX - Duration::from_millis(16))
    );
    assert!(!host.submit_frame(0), "earlier frame_id must not release frame 1 hold");
    assert!(host.submit_frame(1), "GPU submit of frame 1 releases initial pts == 0 hold");
    assert_eq!(host.hold.poll(false, t1 + Duration::from_millis(20)), FirstFrameHold::Inactive);

    // Mid-clip seek (1.5 s) does not arm the pts == 0 hold via is_start_seek.
    host.seek_to(1.5, true, 1.0);
    host.seeking = false;
    assert!(!host.queue_frame(sample_bgra_frame(4, 4), 1.5, t1 + Duration::from_millis(30)));
    host.next_frame = None;

    // Turn 3: EOS while looping -> Effect::Restart(1.0) calls host.restart(), re-arming the latch.
    let t2 = t1 + Duration::from_millis(40);
    host.current_time = 4.0;
    host.ended = true;
    assert!(run_linux_turn(&mut ctl, &source, &[], &mut host, t2, true));
    assert_eq!(host.restarts, vec![1.0]);
    assert!(ctl.is_seeking(), "loop restart waits for post-flush pts == 0 frame");
    assert_eq!(ctl.time, 0.0);
    assert!(host.queue_frame(sample_bgra_frame(4, 4), 0.0, t2), "restart must rearm pts == 0 hold");
    assert_eq!(
        host.hold.poll(host.next_frame.is_some(), t2 + Duration::from_millis(16)),
        FirstFrameHold::Hold(FIRST_FRAME_HOLD_MAX - Duration::from_millis(16))
    );

    // Turn 4: post-restart pts == 0 lands (frame_id = 2), stays held until GPU submits frame 2.
    let t3 = t2 + Duration::from_millis(20);
    assert!(run_linux_turn(&mut ctl, &source, &[], &mut host, t3, true));
    assert!(!ctl.is_seeking());
    assert_eq!(ctl.presented, Some(0.0));
    assert_eq!(host.pushed_ids, vec![1, 2]);
    assert_eq!(
        host.hold.poll(host.next_frame.is_some(), t3 + Duration::from_millis(16)),
        FirstFrameHold::Hold(FIRST_FRAME_HOLD_MAX - Duration::from_millis(16))
    );
    assert!(!host.submit_frame(1), "stale frame 1 submit must not release restarted frame 2 hold");
    assert!(host.submit_frame(2), "GPU submit of frame 2 releases loop-restart pts == 0 hold");
    assert_eq!(host.hold.poll(false, t3 + Duration::from_millis(20)), FirstFrameHold::Inactive);
}
