use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use super::{
    FrameUpload, LayerSink, MAX_FRAME_BYTES, MAX_FRAME_DIM, MacFrames, bitmap_info_bits, frame_len,
    sanitize_scale,
};
use crate::ResizeAnchor;
use crate::platform::cpu_frames::Put;

#[derive(Clone, Debug, PartialEq)]
struct RecordedUpload {
    bytes: Vec<u8>,
    width: u32,
    height: u32,
    stride: usize,
    scale: f64,
    alpha: bool,
    bitmap_info: u32,
}

struct RecordingSink {
    uploads: Vec<RecordedUpload>,
    scales: Vec<f64>,
    anchors: Vec<ResizeAnchor>,
    alphas: Vec<bool>,
    teardowns: Arc<AtomicUsize>,
    present_ok: bool,
}

impl RecordingSink {
    fn new() -> (Self, Arc<AtomicUsize>) {
        let teardowns = Arc::new(AtomicUsize::new(0));
        (
            Self {
                uploads: Vec::new(),
                scales: Vec::new(),
                anchors: Vec::new(),
                alphas: Vec::new(),
                teardowns: teardowns.clone(),
                present_ok: true,
            },
            teardowns,
        )
    }
}

impl LayerSink for RecordingSink {
    fn set_scale(&mut self, scale: f64) {
        self.scales.push(scale);
    }

    fn set_anchor(&mut self, anchor: ResizeAnchor) {
        self.anchors.push(anchor);
    }

    fn set_alpha(&mut self, alpha: bool) {
        self.alphas.push(alpha);
    }

    fn present(&mut self, upload: FrameUpload<'_>) -> bool {
        self.uploads.push(RecordedUpload {
            bytes: upload.bytes.to_vec(),
            width: upload.width,
            height: upload.height,
            stride: upload.stride,
            scale: upload.scale,
            alpha: upload.alpha,
            bitmap_info: upload.bitmap_info,
        });
        self.present_ok
    }

    fn teardown(&mut self) {
        self.teardowns.fetch_add(1, Ordering::Relaxed);
    }
}

#[test]
fn macos_bitmap_info_selects_little_endian_bgra_for_alpha_and_opaque() {
    // 32-bit little-endian (2 << 12 = 0x2000) | PremultipliedFirst (2) vs NoneSkipFirst (6).
    assert_eq!(bitmap_info_bits(true), 0x2002);
    assert_eq!(bitmap_info_bits(false), 0x2006);
}

#[test]
fn macos_frame_len_is_checked_and_capped() {
    assert_eq!(frame_len((1, 1)), Some(4));
    assert_eq!(frame_len((1600, 1000)), Some(6_400_000));
    assert_eq!(MAX_FRAME_BYTES, 256 * 1024 * 1024);
    assert_eq!(frame_len((8192, 8192)), Some(MAX_FRAME_BYTES));
    assert_eq!(frame_len((8192, 8193)), None);
    assert_eq!(frame_len((MAX_FRAME_DIM, MAX_FRAME_DIM)), None);
    assert_eq!(frame_len((u32::MAX, u32::MAX)), None);
    assert_eq!(frame_len((u32::MAX, 1)), None);
}

#[test]
fn macos_sanitize_scale_rejects_invalid_values() {
    assert_eq!(sanitize_scale(2.0), Some(2.0));
    assert_eq!(sanitize_scale(1.0), Some(1.0));
    assert_eq!(sanitize_scale(0.0), None);
    assert_eq!(sanitize_scale(-1.0), None);
    assert_eq!(sanitize_scale(f64::NAN), None);
    assert_eq!(sanitize_scale(f64::INFINITY), None);
}

#[test]
fn macos_frames_present_resize_damage_and_cleanup() {
    let (sink, teardowns) = RecordingSink::new();
    let mut frames = MacFrames::with_sink(sink, false, 2.0, ResizeAnchor::TopLeft);
    assert!(!frames.has_alpha());
    assert_eq!(frames.last(), None);

    // First frame: new buffer is not kept; full present uploads exact BGRA bytes.
    let canvas = frames.begin((4, 2)).expect("4x2 buffer");
    assert!(!canvas.kept);
    assert_eq!(canvas.stride, 16);
    assert_eq!(canvas.bytes.len(), 32);
    canvas.bytes.fill(0x5A);
    assert!(frames.present(Put::All));
    assert_eq!(frames.sink().uploads.len(), 1);
    let first = &frames.sink().uploads[0];
    assert_eq!((first.width, first.height, first.stride), (4, 2, 16));
    assert_eq!(first.scale, 2.0);
    assert!(!first.alpha);
    assert_eq!(first.bitmap_info, bitmap_info_bits(false));
    assert_eq!(first.bytes, vec![0x5A; 32]);
    assert_eq!(frames.last(), Some((vec![0x5A; 32], (4, 2))));

    // Second frame at same size: buffer is kept; empty damage skips layer upload.
    let canvas = frames.begin((4, 2)).expect("same size");
    assert!(canvas.kept);
    assert!(!frames.present(Put::Rects(&[])));
    assert_eq!(frames.sink().uploads.len(), 1);

    // Out-of-bounds damage rect also skips upload.
    assert!(!frames.present(Put::Rects(&[[10, 10, 20, 20]])));
    assert_eq!(frames.sink().uploads.len(), 1);

    // Non-empty in-bounds damage rect uploads updated buffer snapshot.
    let canvas = frames.begin((4, 2)).expect("same size");
    assert!(canvas.kept);
    canvas.bytes[0..4].copy_from_slice(&[0x10, 0x20, 0x30, 0xFF]);
    assert!(frames.present(Put::Rects(&[[0, 0, 1, 1]])));
    assert_eq!(frames.sink().uploads.len(), 2);
    assert_eq!(&frames.sink().uploads[1].bytes[0..4], &[0x10, 0x20, 0x30, 0xFF]);

    // Resize allocates a fresh buffer, resets `kept` to false, and presents the new size.
    let canvas = frames.begin((6, 3)).expect("resized 6x3");
    assert!(!canvas.kept);
    assert_eq!(canvas.stride, 24);
    assert_eq!(canvas.bytes.len(), 72);
    canvas.bytes.fill(0xAB);
    assert!(frames.present(Put::All));
    assert_eq!(frames.sink().uploads.len(), 3);
    assert_eq!(
        (
            frames.sink().uploads[2].width,
            frames.sink().uploads[2].height,
            frames.sink().uploads[2].stride,
        ),
        (6, 3, 24)
    );
    assert_eq!(frames.last(), Some((vec![0xAB; 72], (6, 3))));

    // `forget` invalidates kept status without reallocating.
    frames.forget();
    let canvas = frames.begin((6, 3)).expect("still 6x3");
    assert!(!canvas.kept);

    // Zero dimensions clamp to 1x1 cleanly.
    let canvas = frames.begin((0, 0)).expect("clamped 1x1");
    assert!(!canvas.kept);
    assert_eq!((canvas.stride, canvas.bytes.len()), (4, 4));

    // Oversized frame past 256 MiB is rejected cleanly without panicking or losing prior buffer.
    assert!(frames.begin((MAX_FRAME_DIM, MAX_FRAME_DIM)).is_none());

    // Dropping frames runs sink cleanup once.
    assert_eq!(teardowns.load(Ordering::Relaxed), 0);
    drop(frames);
    assert_eq!(teardowns.load(Ordering::Relaxed), 1);
}

#[test]
fn macos_frames_sync_scale_anchor_and_alpha_mode() {
    let (sink, _teardowns) = RecordingSink::new();
    let mut frames = MacFrames::with_sink(sink, true, 1.0, ResizeAnchor::TopLeft);
    assert!(frames.has_alpha());

    // Duplicate or invalid scales do not notify sink.
    frames.set_scale(1.0);
    frames.set_scale(0.0);
    frames.set_scale(-2.0);
    frames.set_scale(f64::NAN);
    frames.set_scale(f64::INFINITY);
    assert!(frames.sink().scales.is_empty());

    // Valid new scale notifies sink and propagates into uploads.
    frames.set_scale(2.0);
    assert_eq!(frames.sink().scales, vec![2.0]);

    // Anchor updates notify sink only on change.
    frames.set_anchor(ResizeAnchor::TopLeft);
    assert!(frames.sink().anchors.is_empty());
    frames.set_anchor(ResizeAnchor::BottomRight);
    assert_eq!(frames.sink().anchors, vec![ResizeAnchor::BottomRight]);

    let canvas = frames.begin((2, 2)).expect("2x2");
    canvas.bytes.copy_from_slice(&[0, 0, 128, 128].repeat(4));
    assert!(frames.present(Put::All));
    let up = &frames.sink().uploads[0];
    assert!(up.alpha);
    assert_eq!(up.scale, 2.0);
    assert_eq!(up.bitmap_info, bitmap_info_bits(true));
}

#[test]
fn macos_frames_paint_with_cpu_painter_across_resize_and_degraded_blur() {
    use crate::render::cpu_boot::{CpuPainter, NeedsGpu, Scene, Target};
    use crate::{Color, Env, Runtime, el};

    let (sink, teardowns) = RecordingSink::new();
    let mut frames = MacFrames::with_sink(sink, false, 2.0, ResizeAnchor::TopLeft);
    let mut painter = CpuPainter::new(1);

    let mut rt = Runtime::new(
        false,
        |blurred, _| {
            let box_el = el().size(16.0, 16.0).fill(Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 });
            if *blurred { box_el.blur(6.0) } else { box_el }
        },
        (16.0, 16.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Frame 1: standard CPU paint at 16x16.
    let canvas = frames.begin((16, 16)).expect("16x16");
    let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (16, 16), rt.clear_color());
    let painted = painter
        .paint(&scene, &mut Target::with_stride(canvas.bytes, 16, 16, canvas.stride))
        .expect("standard frame paints on CPU");
    assert!(!painted.rects.is_empty());
    assert!(frames.present(Put::All));
    assert_eq!(frames.sink().uploads.len(), 1);
    // Top-left pixel is red in BGRA order: [0, 0, 255, 255].
    assert_eq!(&frames.sink().uploads[0].bytes[0..4], &[0, 0, 255, 255]);

    // Frame 2: enable blur (NeedsGpu::LayerBlur) and resize to 24x12 -> degraded CPU paint succeeds.
    rt.update(|blurred, _| *blurred = true);
    rt.set_viewport((24.0, 12.0), 1.0);
    rt.frame(0.016);
    let canvas = frames.begin((24, 12)).expect("24x12");
    assert!(!canvas.kept);
    painter.forget();
    let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (24, 12), rt.clear_color());
    assert_eq!(scene.needs_gpu(), Some(NeedsGpu::LayerBlur));
    let painted = painter
        .paint(&scene.degraded(true), &mut Target::with_stride(canvas.bytes, 24, 12, canvas.stride))
        .expect("degraded frame paints on CPU without Metal");
    assert!(!painted.rects.is_empty());
    assert!(frames.present(Put::All));
    assert_eq!(frames.sink().uploads.len(), 2);
    assert_eq!((frames.sink().uploads[1].width, frames.sink().uploads[1].height), (24, 12));

    drop(frames);
    assert_eq!(teardowns.load(Ordering::Relaxed), 1);
}

#[test]
fn mac_frames_set_alpha_switches_sink_and_bitmap_info() {
    let (sink, _teardowns) = RecordingSink::new();
    let mut frames = MacFrames::with_sink(sink, false, 1.0, ResizeAnchor::TopLeft);
    assert!(!frames.has_alpha());
    assert!(!frames.set_alpha(false));
    assert!(frames.set_alpha(true));
    assert!(frames.has_alpha());
    assert_eq!(frames.sink().alphas, vec![true]);

    let canvas = frames.begin((8, 4)).expect("8x4");
    canvas.bytes.fill(0x80);
    assert!(frames.present(Put::All));
    assert!(frames.sink().uploads.last().unwrap().alpha);
    assert_eq!(frames.sink().uploads.last().unwrap().bitmap_info, bitmap_info_bits(true));

    assert!(frames.set_alpha(false));
    assert!(!frames.has_alpha());
    assert_eq!(frames.sink().alphas, vec![true, false]);
    assert!(frames.present(Put::All));
    assert!(!frames.sink().uploads.last().unwrap().alpha);
    assert_eq!(frames.sink().uploads.last().unwrap().bitmap_info, bitmap_info_bits(false));
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
#[test]
fn macos_core_animation_sink_presents_cgimage_resizes_and_cleans_up_without_metal() {
    use rune_objc::{
        AnyObject, BOOL, CGPoint, CGRect, CGSize, NSString, Retained, YES, from_objc_bool,
        lookup_class, msg_send,
    };

    // SAFETY: off-screen CALayer used on this thread only; does not touch Metal.
    let root: Retained<AnyObject> = unsafe {
        let raw: *mut AnyObject = msg_send![lookup_class(c"CALayer").unwrap(), new];
        Retained::from_retained(raw).unwrap()
    };
    // SAFETY: `root` is a live CALayer.
    unsafe {
        let (): () = msg_send![&*root, setGeometryFlipped: YES];
        let (): () = msg_send![&*root, setBounds: CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(32.0, 16.0))];
    }

    let mut frames = super::Frames::for_root_layer_test(
        root.clone(),
        false,
        2.0,
        crate::MacColorSpace::Srgb,
        ResizeAnchor::TopLeft,
    )
    .expect("CoreAnimationSink without Metal");

    let canvas = frames.begin((64, 32)).expect("64x32");
    canvas.bytes.fill(0xFF);
    assert!(frames.present(Put::All));

    // SAFETY: reading properties on the live sublayer owned by `frames`.
    unsafe {
        let layer = frames.sink().layer();
        let contents: *const AnyObject = msg_send![layer, contents];
        assert!(!contents.is_null(), "CGImage assigned to CALayer.contents");
        let scale: f64 = msg_send![layer, contentsScale];
        assert_eq!(scale, 2.0);
        let gravity: *const AnyObject = msg_send![layer, contentsGravity];
        assert!(!gravity.is_null());
        assert_eq!(NSString::read_ptr(gravity), "bottomLeft");
        let opaque: BOOL = msg_send![layer, isOpaque];
        assert!(from_objc_bool(opaque));
        let z: f64 = msg_send![layer, zPosition];
        assert_eq!(z, crate::system_material::CONTENT_LAYER_Z_POSITION);
        let superlayer: *mut AnyObject = msg_send![layer, superlayer];
        assert_eq!(superlayer, Retained::as_ptr(&root));
    }

    // Update bounds, scale, and anchor; verify sublayer follows.
    // SAFETY: `root` is a live CALayer owned by this test.
    unsafe {
        let _: () = msg_send![&*root, setBounds: CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(40.0, 20.0))];
    }
    frames.set_scale(1.0);
    frames.set_anchor(ResizeAnchor::BottomRight);
    let canvas = frames.begin((40, 20)).expect("40x20");
    canvas.bytes.fill(0x80);
    assert!(frames.present(Put::All));

    // SAFETY: `frames.sink().layer()` is a live CALayer; retaining keeps it readable after `drop(frames)`.
    let sublayer_ptr: Retained<AnyObject> = unsafe {
        Retained::retain_raw(std::ptr::from_ref(frames.sink().layer()).cast_mut()).unwrap()
    };
    // SAFETY: `sublayer_ptr` is a live retained CALayer.
    unsafe {
        let frame: CGRect = msg_send![&*sublayer_ptr, frame];
        assert_eq!(frame.size, CGSize::new(40.0, 20.0));
        let scale: f64 = msg_send![&*sublayer_ptr, contentsScale];
        assert_eq!(scale, 1.0);
        let gravity: *const AnyObject = msg_send![&*sublayer_ptr, contentsGravity];
        assert!(!gravity.is_null());
        assert_eq!(NSString::read_ptr(gravity), "topRight");
    }

    // Dropping clears contents and detaches from superlayer.
    drop(frames);
    // SAFETY: `sublayer_ptr` is still retained by this test after `frames` dropped.
    unsafe {
        let contents: *const AnyObject = msg_send![&*sublayer_ptr, contents];
        assert!(contents.is_null(), "Drop clears CALayer.contents");
        let superlayer: *const AnyObject = msg_send![&*sublayer_ptr, superlayer];
        assert!(superlayer.is_null(), "Drop removes sublayer from superlayer");
    }
}
