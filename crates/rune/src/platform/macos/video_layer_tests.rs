use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use objc2_core_foundation::{CFDictionary, CFNumber, CFString};
use objc2_core_graphics::CGColorSpace;
use objc2_foundation::{NSDictionary, NSString};
use objc2_metal::{
    MTLCommandBuffer, MTLCommandQueue, MTLCreateSystemDefaultDevice, MTLDevice, MTLOrigin, MTLPixelFormat, MTLRegion,
    MTLSize, MTLStorageMode, MTLTexture, MTLTextureDescriptor, MTLTextureUsage,
};
use rune_media::native_surface::{ColorGamut, ColorInfo, NativeSurface, SurfaceFit, SurfaceRenderer};

use super::*;

#[link(name = "IOSurface", kind = "framework")]
unsafe extern "C" {
    fn IOSurfaceCreate(properties: *const std::ffi::c_void) -> *mut std::ffi::c_void;
    fn IOSurfaceLock(buffer: *mut std::ffi::c_void, options: u32, seed: *mut u32) -> i32;
    fn IOSurfaceUnlock(buffer: *mut std::ffi::c_void, options: u32, seed: *mut u32) -> i32;
    fn IOSurfaceGetBaseAddress(buffer: *mut std::ffi::c_void) -> *mut u8;
    fn IOSurfaceGetBytesPerRow(buffer: *mut std::ffi::c_void) -> usize;
    fn IOSurfaceIncrementUseCount(buffer: *const std::ffi::c_void);
    fn IOSurfaceDecrementUseCount(buffer: *const std::ffi::c_void);
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: *const std::ffi::c_void);
}

#[link(name = "QuartzCore", kind = "framework")]
unsafe extern "C" {
    static kCARendererColorSpace: &'static NSString;
    static kCARendererMetalCommandQueue: &'static NSString;
    fn CACurrentMediaTime() -> f64;
}

type Rgba = [u8; 4];

const W: u32 = 160;
const H: u32 = 120;
const WINDOW: Rgba = [30, 34, 40, 255];
const DIALOG: Rgba = [245, 245, 245, 255];
const BANNER: Rgba = [190, 40, 40, 255];

fn rgba_buffer(w: u32, h: u32, color: ColorInfo, pixel: impl Fn(u32, u32) -> Rgba) -> PixelBuffer {
    let keys = ["IOSurfaceWidth", "IOSurfaceHeight", "IOSurfaceBytesPerElement", "IOSurfacePixelFormat"]
        .map(CFString::from_static_str);
    let values = [w as i32, h as i32, 4, u32::from_be_bytes(*b"RGBA") as i32].map(CFNumber::new_i32);
    let dict = CFDictionary::from_slices(&keys.each_ref().map(|k| &**k), &values.each_ref().map(|v| &**v));
    // SAFETY: a new surface of `w` by `h` RGBA pixels, written under its lock, that the buffer
    // retains before this reference to it goes.
    unsafe {
        let raw = IOSurfaceCreate((dict.as_opaque() as *const CFDictionary).cast());
        assert!(!raw.is_null());
        assert_eq!(IOSurfaceLock(raw, 0, std::ptr::null_mut()), 0);
        let (base, stride) = (IOSurfaceGetBaseAddress(raw), IOSurfaceGetBytesPerRow(raw));
        for y in 0..h {
            for x in 0..w {
                let at = base.add(y as usize * stride + x as usize * 4);
                std::ptr::copy_nonoverlapping(pixel(x, y).as_ptr(), at, 4);
            }
        }
        assert_eq!(IOSurfaceUnlock(raw, 0, std::ptr::null_mut()), 0);
        let buffer = PixelBuffer::from_iosurface(raw, color).unwrap();
        CFRelease(raw);
        buffer
    }
}

/// Always with the same frame id: apps may number their frames as they like.
fn show(surface: &NativeSurface, pixel: Rgba) {
    surface.push(rgba_buffer(64, 48, ColorInfo::default(), |_, _| pixel), 0).unwrap();
}

fn draw(surface: &NativeSurface, rect: [f32; 4]) -> SurfaceDraw {
    let mut draw = SurfaceDraw::new(surface.clone(), rect);
    draw.fit = SurfaceFit::Stretch;
    draw.clip = [0.0, 0.0, W as f32, H as f32];
    draw
}

fn instance(rect: [f32; 4], kind: Kind) -> Instance {
    Instance {
        rect,
        radii: [0.0; 4],
        fill: [1.0; 4],
        border: [0.0; 4],
        params: [0.0, kind.as_f32(), 0.0, 1.0],
        uv: [0.0; 4],
        clip: [0.0, 0.0, W as f32, H as f32],
        fade: [0; 4],
    }
}

fn layers() -> (VideoLayers, Retained<AnyObject>) {
    let mut layers = VideoLayers::new(Rc::new(Cell::new(PresentFlag::default())));
    assert!(!layers.on, "an app that doesn't ask for layers gets none");
    layers.on = true;
    let (root, metal) = (new_layer().unwrap(), new_layer().unwrap());
    let bounds = CGRect { origin: CGPoint { x: 0.0, y: 0.0 }, size: CGSize { width: W.into(), height: H.into() } };
    // SAFETY: live `CALayer`s of this test's, as a window's content view and Metal layer are.
    unsafe {
        let _: () = msg_send![&*root, setFrame: bounds];
        let _: () = msg_send![&*root, setGeometryFlipped: Bool::YES];
        let _: () = msg_send![&*metal, setFrame: bounds];
        let _: () = msg_send![&*root, addSublayer: &*metal];
    }
    layers.host = Some(HostLayers { root: root.clone(), metal });
    (layers, root)
}

fn frame() -> Frame {
    Frame { scale: 1.0, blended: true, punch: PunchState::Ready, plain: true }
}

/// A frame the window paints and presents. Returns whether its layers present with it.
fn paint(layers: &mut VideoLayers, draws: &[SurfaceDraw], instances: &[Instance]) -> bool {
    let sync = layers.plan(draws, instances, frame());
    layers.present(None, || {});
    sync
}

#[test]
fn a_layer_covers_whole_pixels_and_shows_its_part_of_the_picture() {
    let place = Place { image: [10.0, 20.0, 200.0, 100.0], shown: [40.5, 20.0, 180.0, 119.5], scale: 2.0 };
    let (frame, contents) = layer_rects(&place);
    let list = |r: CGRect| [r.origin.x, r.origin.y, r.size.width, r.size.height];
    assert_eq!(list(frame), [20.0, 10.0, 70.0, 50.0]);
    assert_eq!(list(contents), [0.15, 0.0, 0.7, 1.0]);
}

#[test]
fn only_a_picture_a_layer_shows_as_the_window_would_goes_on_one() {
    let a = NativeSurface::new();
    let base = draw(&a, [20.0, 20.0, 64.0, 48.0]);
    let fits = |d: &SurfaceDraw| layerable(0, std::slice::from_ref(d), 1.0).is_some();
    assert!(!fits(&base), "no frame yet");
    show(&a, DIALOG);
    assert!(fits(&base));
    assert!(layerable(0, &[base.clone(), base.clone()], 1.0).is_none(), "drawn twice");
    let mut faint = base.clone();
    faint.opacity = 0.5;
    assert!(!fits(&faint));
    assert!(!fits(&base.clone().with_invert_colors(true)));
    assert!(!fits(&base.clone().with_image_filter(ImageFilter::Nearest)));
    let mut outside = base.clone();
    outside.clip = [100.0, 0.0, 160.0, 120.0];
    assert!(!fits(&outside));
    a.set_mirrored(true);
    assert!(!fits(&base), "mirrored");
    a.set_mirrored(false);
    let wide = ColorInfo { gamut: ColorGamut::DisplayP3, ..ColorInfo::default() };
    a.push(rgba_buffer(64, 48, wide, |_, _| DIALOG), 1).unwrap();
    assert!(!fits(&base), "another gamut");
}

#[test]
fn the_window_paints_a_picture_that_something_over_it_reads() {
    let (a, b) = (NativeSurface::new(), NativeSurface::new());
    show(&a, DIALOG);
    show(&b, BANNER);
    let below = draw(&a, [20.0, 20.0, 64.0, 48.0]);
    let over = instance([30.0, 30.0, 20.0, 20.0], Kind::Rect);
    let reads = |instances: &[Instance]| read_below(0, std::slice::from_ref(&below), instances);
    assert!(!reads(&[over]), "a menu paints over the hole");
    assert!(reads(&[Instance { params: [4.0, Kind::BackdropBlur.as_f32(), 0.0, 1.0], ..over }]));
    assert!(reads(&[Instance { params: [0.0, Kind::Effect.as_f32(), 0.0, 1.0], ..over }]));
    assert!(!reads(&[instance([100.0, 80.0, 20.0, 20.0], Kind::BackdropBlur)]), "elsewhere");
    let mut after = below.clone();
    after.before_instance = 1;
    assert!(!read_below(0, &[after], &[instance([0.0, 0.0, 160.0, 120.0], Kind::BackdropBlur)]), "under it");
    let corner = draw(&b, [70.0, 50.0, 64.0, 48.0]);
    assert!(read_below(0, &[below.clone(), corner.clone()], &[]), "another picture over it");
    assert!(!read_below(1, &[below, corner], &[]));
}

#[test]
fn a_picture_waits_to_stand_still_and_for_a_metal_layer_that_blends() {
    let (mut layers, _root) = layers();
    let a = NativeSurface::new();
    show(&a, DIALOG);
    let at = |x: f32| [draw(&a, [x, 20.0, 64.0, 48.0])];
    layers.plan(&at(20.0), &[], frame());
    assert!(layers.punched().is_empty() && layers.take_again());
    layers.plan(&at(24.0), &[], frame());
    assert!(layers.punched().is_empty() && layers.take_again(), "it moved");
    let opaque = Frame { blended: false, ..frame() };
    layers.plan(&at(24.0), &[], opaque);
    assert!(layers.punched().is_empty() && layers.needs_frame());
    assert_eq!(layers.take_alpha(), Some(true));
    layers.alpha_refused();
    layers.plan(&at(24.0), &[], opaque);
    assert!(!layers.take_again() && !layers.needs_frame(), "refused, it asks no more");
    assert!(layers.plan(&at(24.0), &[], frame()));
    assert_eq!(layers.punched(), [a.key()]);
    // That frame never got its drawable: the next one still brings the layer.
    assert!(layers.plan(&at(24.0), &[], frame()));
    layers.present(None, || {});
    assert!(layers.shows(a.key()) && !layers.plan(&at(24.0), &[], frame()));
    layers.present(None, || {});
    // A frame that wasn't prepared (a pose-only one) leaves it on its layer, and its hole.
    assert_eq!(layers.punched(), [a.key()]);
    layers.present(None, || {});
    assert!(layers.shows(a.key()));
    // Once nothing wants a layer the Metal layer is opaque again, but not at once.
    assert!(paint(&mut layers, &[], &[]) && !layers.any());
    let due = layers.deadline().unwrap() + OPAQUE_AFTER;
    assert!(layers.wake(due) && layers.needs_frame());
    layers.plan(&[], &[], frame());
    assert_eq!(layers.take_alpha(), Some(false));
}

/// The engine draws into a frame's surface again as soon as it has it back, and Cover counts a
/// frame that is back as one nobody sees any more.
#[test]
fn a_replaced_frame_is_kept_while_the_window_server_reads_it() {
    let (mut layers, root) = layers();
    let released = Arc::new(AtomicUsize::new(0));
    let a = NativeSurface::new();
    let push = |pixel| {
        let released = released.clone();
        let count = move || {
            released.fetch_add(1, Ordering::SeqCst);
        };
        let buffer = rgba_buffer(64, 48, ColorInfo::default(), |_, _| pixel).on_release(count);
        let raw = buffer.io_surface_ptr().unwrap();
        a.push(buffer, 0).unwrap();
        raw
    };
    let first = push(DIALOG);
    let draws = [draw(&a, [20.0, 20.0, 64.0, 48.0])];
    paint(&mut layers, &draws, &[]);
    paint(&mut layers, &draws, &[]);
    assert!(layers.shows(a.key()));
    // SAFETY: `first` lives until its release is counted, which the uses taken here hold back.
    unsafe { IOSurfaceIncrementUseCount(first) };
    let second = push(BANNER);
    assert!(layers.swap(&draws, frame()));
    let soon = crate::time::now() + LOOK_AGAIN;
    layers.wake(soon);
    assert_eq!(released.load(Ordering::SeqCst), 0, "still on screen");
    assert!(layers.deadline().is_some(), "and looked at again");
    let later = soon + Duration::from_secs(2);
    layers.wake(later);
    assert_eq!(released.load(Ordering::SeqCst), 0, "never force-released while in use");
    // SAFETY: as above.
    unsafe { IOSurfaceDecrementUseCount(first) };
    layers.wake(later + LOOK_AGAIN_SLOW);
    assert_eq!(released.load(Ordering::SeqCst), 1);
    // The same when the picture leaves the window, or the window hides.
    // SAFETY: as above.
    unsafe { IOSurfaceIncrementUseCount(second) };
    a.clear();
    layers.clear();
    assert_eq!(released.load(Ordering::SeqCst), 1, "still on screen");
    // SAFETY: as above.
    unsafe { IOSurfaceDecrementUseCount(second) };
    layers.wake(crate::time::now() + LOOK_AGAIN);
    assert_eq!(released.load(Ordering::SeqCst), 2);
    assert!(layers.deadline().is_none());
    // SAFETY: a live layer's sublayers: the test's Metal layer alone.
    let left: usize = unsafe {
        let sublayers: *mut AnyObject = msg_send![&*root, sublayers];
        msg_send![sublayers, count]
    };
    assert_eq!(left, 1);
}

#[test]
fn a_third_unchanged_paint_does_not_pin_the_previous_frame_across_swap() {
    let (mut layers, _root) = layers();
    let released = Arc::new(AtomicUsize::new(0));
    let a = NativeSurface::new();
    let push = |pixel| {
        let released = released.clone();
        let buffer = rgba_buffer(64, 48, ColorInfo::default(), |_, _| pixel).on_release(move || {
            released.fetch_add(1, Ordering::SeqCst);
        });
        a.push(buffer, 0).unwrap();
    };
    push(DIALOG);
    let draws = [draw(&a, [20.0, 20.0, 64.0, 48.0])];
    paint(&mut layers, &draws, &[]);
    paint(&mut layers, &draws, &[]);
    assert!(layers.shows(a.key()));
    // Third paint with identical place and revision takes `present`'s early return; it must clear
    // `entry.next` and release `PresentFlag::video_layers`.
    let mut flag = layers.flag.get();
    flag.video_layers(true);
    layers.flag.set(flag);
    assert!(!paint(&mut layers, &draws, &[]));
    assert!(!layers.flag.get().written(), "prepared early return must reset PresentFlag");
    assert!(layers.entries.iter().all(|e| e.next.is_none()));

    push(BANNER);
    assert!(layers.swap(&draws, frame()));
    assert_eq!(released.load(Ordering::SeqCst), 0, "waits one post-flush tick before releasing");
    layers.wake(crate::time::now() + LOOK_AGAIN);
    assert_eq!(released.load(Ordering::SeqCst), 1, "entry.next must not pin the first frame");
}

#[test]
fn cancel_clear_and_failed_punch_leave_no_stale_state() {
    let (mut layers, _root) = layers();
    let a = NativeSurface::new();
    show(&a, DIALOG);
    let draws = [draw(&a, [20.0, 20.0, 64.0, 48.0])];
    paint(&mut layers, &draws, &[]);
    paint(&mut layers, &draws, &[]);
    assert!(layers.shows(a.key()));

    // Plan removing `a`, then miss the drawable and cancel: `a` is still mounted and stays tracked.
    assert!(layers.plan(&[], &[], frame()));
    let mut flag = layers.flag.get();
    flag.video_layers(true);
    layers.flag.set(flag);
    layers.cancel(None);
    assert!(!layers.prepared && layers.leaving.is_empty());
    assert!(layers.shows(a.key()));
    assert_eq!(layers.punched(), [a.key()]);
    assert!(!layers.flag.get().written());

    // `clear` also clears `PresentFlag::video_layers`.
    let mut flag = layers.flag.get();
    flag.video_layers(true);
    layers.flag.set(flag);
    layers.clear();
    assert!(!layers.flag.get().written());
    assert!(!layers.any());

    // A permanently failed punch pipeline must neither spin `again` nor request blending.
    let (mut fresh, _root) = self::layers();
    let failed = Frame { blended: false, punch: PunchState::Failed, ..frame() };
    fresh.plan(&draws, &[], failed);
    let _ = fresh.take_again();
    fresh.plan(&draws, &[], failed);
    assert!(!fresh.take_again() && !fresh.needs_frame() && fresh.punched().is_empty());
}

/// A window as Core Animation composites it: Rune's own pixels, with their holes, over the layers.
struct Screen {
    layers: VideoLayers,
    root: Retained<AnyObject>,
    gpu: crate::render::Gpu,
    renderer: SurfaceRenderer,
    target: crate::render::Offscreen,
    device: Retained<objc2::runtime::ProtocolObject<dyn MTLDevice>>,
    queue: Retained<objc2::runtime::ProtocolObject<dyn MTLCommandQueue>>,
    painted: Option<PixelBuffer>,
}

impl Screen {
    fn new() -> Option<Self> {
        let gpu = crate::render::Gpu::test_headless()?;
        let device = MTLCreateSystemDefaultDevice()?;
        let queue = device.newCommandQueue()?;
        let mut renderer = SurfaceRenderer::new(&gpu.device, crate::render::OFFSCREEN_FORMAT);
        loop {
            match renderer.punch_state() {
                PunchState::Ready => break,
                PunchState::Building => std::thread::sleep(Duration::from_millis(2)),
                PunchState::Failed => panic!("punch pipeline failed to compile"),
            }
        }
        let target = crate::render::Offscreen::new(&gpu.device, W, H);
        let (layers, root) = layers();
        Some(Self { layers, root, gpu, renderer, target, device, queue, painted: None })
    }

    /// A frame of the window: `draws`, then opaque boxes over them.
    fn paint(&mut self, draws: &[SurfaceDraw], boxes: &[([u32; 4], Rgba)]) {
        let instances: Vec<_> = boxes.iter().map(|(r, _)| instance(r.map(|v| v as f32), Kind::Rect)).collect();
        self.layers.plan(draws, &instances, frame());
        self.renderer.set_punched(self.layers.punched());
        self.renderer.prepare(&self.gpu.device, &self.gpu.queue, draws, (W, H));
        let mut encoder = self.gpu.device.create_command_encoder(&Default::default());
        let [r, g, b, _] = WINDOW.map(|v| f64::from(v) / 255.0);
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.target.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color { r, g, b, a: 1.0 }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            for i in 0..self.renderer.len() {
                self.renderer.draw_main(&mut pass, i, crate::render::OFFSCREEN_FORMAT, Blend::SourceOver);
            }
        }
        self.target.copy(&mut encoder);
        self.renderer.submit(&self.gpu.queue, encoder);
        let pixels = self.target.read(&self.gpu.device);
        let buffer = rgba_buffer(W, H, ColorInfo::default(), |x, y| {
            let over = boxes.iter().rev().find(|([bx, by, bw, bh], _)| (*bx..bx + bw).contains(&x) && (*by..by + bh).contains(&y));
            over.map_or_else(|| pixels[((y * W + x) * 4) as usize..][..4].try_into().unwrap(), |(_, color)| *color)
        });
        buffer.tag_io_surface_srgb();
        let metal = self.layers.host.as_ref().unwrap().metal.clone();
        // SAFETY: the test's stand-in for a Metal layer takes the frame as `present` would show it.
        self.layers.present(None, || unsafe {
            let _: () = msg_send![&*metal, setOpaque: Bool::NO];
            let _: () = msg_send![&*metal, setContents: buffer.io_surface_ptr().unwrap().cast::<AnyObject>()];
        });
        self.painted = Some(buffer);
    }

    /// What is on the screen at each of `points`.
    fn at<const N: usize>(&self, points: [(u32, u32); N]) -> [Rgba; N] {
        let bounds = CGRect { origin: CGPoint { x: 0.0, y: 0.0 }, size: CGSize { width: W.into(), height: H.into() } };
        // SAFETY: Core Animation renders the test's live layers into a texture of `W` by `H` BGRA
        // pixels, read once the GPU is done with it.
        let bgra = unsafe {
            let descriptor = MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                MTLPixelFormat::BGRA8Unorm, W as usize, H as usize, false,
            );
            descriptor.setUsage(MTLTextureUsage::RenderTarget | MTLTextureUsage::ShaderRead);
            descriptor.setStorageMode(MTLStorageMode::Shared);
            let texture = self.device.newTextureWithDescriptor(&descriptor).unwrap();
            let srgb = CGColorSpace::with_name(Some(&CFString::from_static_str("kCGColorSpaceSRGB"))).unwrap();
            let options = NSDictionary::from_slices(
                &[kCARendererColorSpace, kCARendererMetalCommandQueue],
                &[&*(&*srgb as *const CGColorSpace).cast::<AnyObject>(), &*(&*self.queue as *const _ as *const AnyObject)],
            );
            let class = AnyClass::get(c"CARenderer").unwrap();
            let renderer: Retained<AnyObject> = msg_send![class, rendererWithMTLTexture: &*texture, options: &*options];
            let _: () = msg_send![&*renderer, setBounds: bounds];
            let _: () = msg_send![&*renderer, setLayer: &*self.root];
            let _: () = msg_send![AnyClass::get(c"CATransaction").unwrap(), flush];
            let none = std::ptr::null::<objc2_core_video::CVTimeStamp>();
            let _: () = msg_send![&*renderer, beginFrameAtTime: CACurrentMediaTime(), timeStamp: none];
            let _: () = msg_send![&*renderer, addUpdateRect: bounds];
            let _: () = msg_send![&*renderer, render];
            let _: () = msg_send![&*renderer, endFrame];
            let done = self.queue.commandBuffer().unwrap();
            done.commit();
            done.waitUntilCompleted();
            let mut bgra = vec![0u8; (W * H * 4) as usize];
            texture.getBytes_bytesPerRow_fromRegion_mipmapLevel(
                std::ptr::NonNull::new(bgra.as_mut_ptr().cast()).unwrap(),
                (W * 4) as usize,
                MTLRegion { origin: MTLOrigin { x: 0, y: 0, z: 0 }, size: MTLSize { width: W as usize, height: H as usize, depth: 1 } },
                0,
            );
            bgra
        };
        // Its rows run up from the bottom.
        points.map(|(x, y)| {
            let i = (((H - 1 - y) * W + x) * 4) as usize;
            [bgra[i + 2], bgra[i + 1], bgra[i], bgra[i + 3]]
        })
    }
}

#[track_caller]
fn assert_shows<const N: usize>(screen: &Screen, want: [((u32, u32), Rgba); N]) {
    for (got, (at, want)) in screen.at(want.map(|(at, _)| at)).into_iter().zip(want) {
        assert!(got.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 2), "{at:?}: {got:?}, not {want:?}");
    }
}

#[test]
fn every_frame_shows_the_newest_picture_under_what_is_over_it() {
    let Some(mut screen) = Screen::new() else { return };
    let (a, b) = (NativeSurface::new(), NativeSurface::new());
    let colors: [Rgba; 9] = [
        [220, 60, 50, 255], [50, 180, 70, 255], [40, 110, 230, 255], [230, 170, 40, 255], [180, 60, 210, 255],
        [40, 200, 190, 255], [210, 110, 60, 255], [120, 210, 90, 255], [20, 20, 25, 255],
    ];
    let at = |s: &NativeSurface, rect| [draw(s, rect)];
    let place = [10.0, 20.0, 80.0, 60.0];
    show(&a, colors[0]);
    screen.paint(&at(&a, place), &[]);
    assert!(!screen.layers.any(), "the window paints it first");
    assert_shows(&screen, [((50, 50), colors[0]), ((5, 5), WINDOW)]);

    show(&a, colors[1]);
    screen.paint(&at(&a, place), &[]);
    assert!(screen.layers.shows(a.key()));
    assert_shows(&screen, [((50, 50), colors[1]), ((10, 20), colors[1]), ((89, 79), colors[1]), ((9, 20), WINDOW), ((90, 79), WINDOW)]);

    // A new frame alone needs nothing of the window.
    show(&a, colors[2]);
    assert!(screen.layers.swap(&at(&a, place), frame()));
    assert_shows(&screen, [((50, 50), colors[2]), ((5, 5), WINDOW)]);

    // A dialog opens over it, and closes.
    let dialog = [([50, 30, 50, 40], DIALOG)];
    show(&a, colors[3]);
    screen.paint(&at(&a, place), &dialog);
    assert_shows(&screen, [((25, 50), colors[3]), ((70, 50), DIALOG), ((95, 50), DIALOG)]);
    show(&a, colors[4]);
    assert!(screen.layers.swap(&at(&a, place), frame()));
    assert_shows(&screen, [((25, 50), colors[4]), ((70, 50), DIALOG)]);
    screen.paint(&at(&a, place), &[]);
    assert_shows(&screen, [((25, 50), colors[4]), ((70, 50), colors[4]), ((95, 50), WINDOW)]);

    // It moves: the window paints it, and its layer is gone from the old place with that frame.
    let moved = [16.0, 24.0, 96.0, 72.0];
    assert!(!screen.layers.swap(&at(&a, moved), frame()));
    show(&a, colors[5]);
    screen.paint(&at(&a, moved), &[]);
    assert!(!screen.layers.any());
    assert_shows(&screen, [((60, 60), colors[5]), ((12, 22), WINDOW)]);
    screen.paint(&at(&a, moved), &[]);
    assert!(screen.layers.any());
    assert_shows(&screen, [((60, 60), colors[5]), ((12, 22), WINDOW)]);

    // Cover, with its banner: nothing of the picture before it is left.
    let banner = [([16, 24, 96, 16], BANNER)];
    show(&a, colors[8]);
    screen.paint(&at(&a, moved), &banner);
    assert_shows(&screen, [((60, 30), BANNER), ((60, 70), colors[8]), ((17, 94), colors[8])]);

    // Its rounded corners are the window's.
    let mut round = draw(&a, moved);
    round.radii = [20.0; 4];
    for _ in 0..2 {
        screen.paint(std::slice::from_ref(&round), &[]);
    }
    assert!(screen.layers.any());
    assert_shows(&screen, [((17, 25), WINDOW), ((110, 94), WINDOW), ((60, 60), colors[8])]);

    // Fitted into a place of another shape, only the picture's own part is a hole.
    let mut fitted = draw(&a, [10.0, 10.0, 96.0, 96.0]);
    fitted.fit = SurfaceFit::Fit;
    for _ in 0..2 {
        screen.paint(std::slice::from_ref(&fitted), &[]);
        assert_shows(&screen, [((58, 14), WINDOW), ((12, 24), colors[8]), ((58, 92), colors[8]), ((58, 102), WINDOW)]);
    }
    assert!(screen.layers.any());

    // Another picture beside it, then both go at once.
    show(&b, colors[6]);
    let both = [draw(&a, [8.0, 20.0, 64.0, 48.0]), draw(&b, [84.0, 20.0, 64.0, 48.0])];
    for _ in 0..2 {
        screen.paint(&both, &[]);
        assert_shows(&screen, [((40, 44), colors[8]), ((116, 44), colors[6]), ((78, 44), WINDOW)]);
    }
    assert!(screen.layers.shows(a.key()) && screen.layers.shows(b.key()));
    // One over the other: the lower one is the window's to paint.
    show(&a, colors[7]);
    let over = [draw(&a, [8.0, 20.0, 64.0, 48.0]), draw(&b, [40.0, 30.0, 64.0, 48.0])];
    for _ in 0..2 {
        screen.paint(&over, &[]);
        assert_shows(&screen, [((20, 24), colors[7]), ((50, 40), colors[6]), ((90, 60), colors[6])]);
    }
    assert!(!screen.layers.shows(a.key()) && screen.layers.shows(b.key()));
    screen.paint(&[], &[]);
    assert!(!screen.layers.any());
    assert_shows(&screen, [((40, 44), WINDOW), ((90, 60), WINDOW)]);
}
