use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use rune_core::live::{Subscription, Wake};

use super::stream::{BeginDecision, FinishOutcome, Phase, SlotEvent};
use super::{AnimationControl, Motion};
use crate::pixels::{Backing, ImageAtlas, Pixels, Placed};
use crate::{
    ColorGamut, Decoded, FrameRgba, Image, ImageCache, ImageError, ImageLimits, State, mip_chain,
    mip_chain_eager,
};

struct WakeProbe {
    count: Arc<AtomicUsize>,
    wake: Arc<Wake>,
    _sub: Arc<Subscription>,
}

impl WakeProbe {
    fn new(source: &Arc<rune_core::live::Source>) -> Self {
        let count = Arc::new(AtomicUsize::new(0));
        let c = Arc::clone(&count);
        let wake = Wake::new(Arc::new(move || {
            c.fetch_add(1, Ordering::SeqCst);
        }));
        let sub = source.subscribe(&wake);
        Self { count, wake, _sub: sub }
    }

    fn count(&self) -> usize {
        self.count.load(Ordering::SeqCst)
    }

    fn reset(&self) -> usize {
        let _ = self.wake.take_visible();
        self.count.swap(0, Ordering::SeqCst)
    }
}

fn pending_image(seed: u8) -> Image {
    let state = Arc::new(State::new([seed; 32], Pixels::new()));
    Image::new(state)
}

fn eager_decoded(colors: &[[u8; 4]], ends: Vec<f64>, gamut: ColorGamut) -> Decoded {
    assert!(colors.len() >= 2 && colors.len() == ends.len());
    let mut chains = colors
        .iter()
        .map(|rgba| mip_chain(4, 4, &rgba.repeat(16)).unwrap().mips);
    let first = chains.next().unwrap();
    Decoded {
        mips: first, blocks: None,
        motion: Some(Box::new(Motion::eager(chains.collect(), ends, None))),
        intrinsic: None,
        gamut,
        opaque: false,
    }
}

fn pixel_at(atlas: &ImageAtlas, placed: Placed) -> [u8; 4] {
    let page = &atlas.pages[placed.page];
    let off = ((placed.rect[1] * page.width + placed.rect[0]) * 4) as usize;
    [page.data()[off], page.data()[off + 1], page.data()[off + 2], page.data()[off + 3]]
}

fn encode_solid_gif(w: u32, h: u32, frames: &[([u8; 4], u32)]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut enc = image::codecs::gif::GifEncoder::new(&mut out);
    enc.set_repeat(image::codecs::gif::Repeat::Infinite).unwrap();
    for &(rgba, delay_ms) in frames {
        let img = image::RgbaImage::from_pixel(w, h, image::Rgba(rgba));
        let delay = image::Delay::from_numer_denom_ms(delay_ms, 1);
        enc.encode_frame(image::Frame::from_parts(img, 0, 0, delay)).unwrap();
    }
    drop(enc);
    out
}

fn encode_rgba_apng(
    w: u32,
    h: u32,
    frames: &[(&[[u8; 4]], u16, u16)],
    cicp: Option<[u8; 4]>,
) -> Vec<u8> {
    let make_png = |pixels: &[[u8; 4]]| {
        let mut raw = Vec::with_capacity((w * h * 4) as usize);
        for p in pixels {
            raw.extend_from_slice(p);
        }
        let mut out = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_raw(w, h, raw)
            .unwrap()
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        out.into_inner()
    };
    let png_chunks = |data: &[u8]| -> Vec<([u8; 4], Vec<u8>)> {
        let mut out = Vec::new();
        let mut pos = 8;
        while pos + 12 <= data.len() {
            let len = u32::from_be_bytes(data[pos..pos + 4].try_into().unwrap()) as usize;
            let kind: [u8; 4] = data[pos + 4..pos + 8].try_into().unwrap();
            let body = data[pos + 8..pos + 8 + len].to_vec();
            out.push((kind, body));
            pos += 12 + len;
        }
        out
    };
    let crc32 = |kind: &[u8; 4], body: &[u8]| -> u32 {
        let mut c = !0u32;
        for &b in kind.iter().chain(body.iter()) {
            c ^= u32::from(b);
            for _ in 0..8 {
                c = (c >> 1) ^ (0xedb8_8320 & 0u32.wrapping_sub(c & 1));
            }
        }
        !c
    };
    let push_chunk = |out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]| {
        out.extend_from_slice(&(body.len() as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out.extend_from_slice(&crc32(kind, body).to_be_bytes());
    };
    let fctl = |seq: u32, num: u16, den: u16| {
        let mut b = Vec::with_capacity(26);
        b.extend_from_slice(&seq.to_be_bytes());
        b.extend_from_slice(&w.to_be_bytes());
        b.extend_from_slice(&h.to_be_bytes());
        b.extend_from_slice(&0u32.to_be_bytes());
        b.extend_from_slice(&0u32.to_be_bytes());
        b.extend_from_slice(&num.to_be_bytes());
        b.extend_from_slice(&den.to_be_bytes());
        b.push(0); // dispose: none
        b.push(0); // blend: source (overwrite alpha cleanly)
        b
    };

    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let first_png = make_png(frames[0].0);
    let first_chunks = png_chunks(&first_png);
    let ihdr = first_chunks.iter().find(|(k, _)| k == b"IHDR").unwrap();
    push_chunk(&mut out, b"IHDR", &ihdr.1);
    if let Some(c) = cicp {
        push_chunk(&mut out, b"cICP", &c);
    }
    let mut actl = Vec::with_capacity(8);
    actl.extend_from_slice(&(frames.len() as u32).to_be_bytes());
    actl.extend_from_slice(&0u32.to_be_bytes()); // infinite loops
    push_chunk(&mut out, b"acTL", &actl);

    let mut seq = 0u32;
    push_chunk(&mut out, b"fcTL", &fctl(seq, frames[0].1, frames[0].2));
    seq += 1;
    for (k, body) in &first_chunks {
        if k == b"IDAT" {
            push_chunk(&mut out, b"IDAT", body);
        }
    }
    for &(pixels, num, den) in &frames[1..] {
        push_chunk(&mut out, b"fcTL", &fctl(seq, num, den));
        seq += 1;
        let png = make_png(pixels);
        for (k, body) in png_chunks(&png) {
            if k == *b"IDAT" {
                let mut fdat = Vec::with_capacity(4 + body.len());
                fdat.extend_from_slice(&seq.to_be_bytes());
                fdat.extend_from_slice(&body);
                push_chunk(&mut out, b"fdAT", &fdat);
                seq += 1;
            }
        }
    }
    push_chunk(&mut out, b"IEND", &[]);
    out
}

#[test]
fn default_control_and_rate_validation() {
    let ctrl = AnimationControl::default();
    assert!(ctrl.is_playing());
    assert_eq!(ctrl.rate(), 1.0);
    assert!(ctrl.looping());
    assert_eq!(ctrl.time(), 0.0);
    assert_eq!(ctrl.current_frame(), 0);

    let img = pending_image(1);
    let view = img.controlled(&ctrl);
    let probe = WakeProbe::new(&view.source);

    // Invalid rates are ignored without waking.
    for bad in [0.0, -0.5, -10.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        ctrl.set_rate(bad);
        assert_eq!(ctrl.rate(), 1.0);
        assert_eq!(probe.count(), 0);
    }

    // Same rate does not wake.
    ctrl.set_rate(1.0);
    assert_eq!(probe.count(), 0);

    // Extreme positive finite rates clamp to Player's 0.01..=64.0 range.
    ctrl.set_rate(0.0001);
    assert_eq!(ctrl.rate(), 0.01);
    assert_eq!(probe.reset(), 1);

    ctrl.set_rate(1000.0);
    assert_eq!(ctrl.rate(), 64.0);
    assert_eq!(probe.reset(), 1);

    // Duplicate play/looping do not wake.
    ctrl.play();
    ctrl.set_looping(true);
    assert_eq!(probe.count(), 0);

    // Clones share transport state.
    let clone = ctrl.clone();
    clone.pause();
    assert!(!ctrl.is_playing());
    assert_eq!(probe.reset(), 1);
    ctrl.pause();
    assert_eq!(probe.count(), 0);
}

#[test]
fn image_metadata_pending_error_still_and_animated() {
    let pending = pending_image(2);
    assert_eq!(pending.frame_count(), 0);
    assert_eq!(pending.duration(), None);
    assert_eq!(pending.frame_ends(), None);

    let err = pending_image(3);
    err.finish(Err(ImageError("corrupt".into())));
    assert_eq!(err.frame_count(), 0);
    assert_eq!(err.duration(), None);
    assert_eq!(err.frame_ends(), None);

    let still = pending_image(4);
    still.finish(mip_chain(2, 2, &[10, 20, 30, 255].repeat(4)));
    assert_eq!(still.frame_count(), 1);
    assert_eq!(still.duration(), None);
    assert_eq!(still.frame_ends(), None);

    let eager = pending_image(5);
    eager.finish(Ok::<_, ImageError>(eager_decoded(
        &[[255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255]],
        vec![0.5, 1.25, 2.0],
        ColorGamut::Srgb,
    )));
    assert_eq!(eager.frame_count(), 3);
    assert_eq!(eager.duration(), Some(2.0));
    assert_eq!(eager.frame_ends(), Some(&[0.5, 1.25, 2.0][..]));

    let cache = ImageCache::new(Arc::new(|| {}));
    let gif = encode_solid_gif(
        8,
        8,
        &[([255, 0, 0, 255], 100), ([0, 255, 0, 255], 200), ([0, 0, 255, 255], 300)],
    );
    let streamed = cache.load_with_limits(gif, ImageLimits::new().with_stream_animations_over(0));
    assert_eq!(streamed.wait(), Ok([8, 8]));
    assert!(streamed.decoded().unwrap().unwrap().motion.as_deref().unwrap().is_stream());
    assert_eq!(streamed.frame_count(), 3);
    let ends = streamed.frame_ends().expect("streamed ends");
    assert_eq!(ends.len(), 3);
    assert!((streamed.duration().unwrap() - 0.6).abs() < 1e-6);
}

#[test]
fn per_view_isolation_shares_backing_and_wakes_only_controlled() {
    let img = pending_image(6);
    let colors = [[255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255], [255, 255, 0, 255]];
    img.finish(Ok::<_, ImageError>(eager_decoded(
        &colors,
        vec![1.0, 2.0, 3.0, 4.0],
        ColorGamut::Srgb,
    )));

    let ctrl_a = AnimationControl::new();
    ctrl_a.pause();
    ctrl_a.seek_frame(2);
    let ctrl_b = AnimationControl::new();
    ctrl_b.set_rate(2.0);

    let view_a = img.controlled(&ctrl_a);
    let view_b = img.pixels().with_animation_control(&ctrl_b);

    // Zero duplicated backing pixels, distinct atlas IDs and wake sources.
    assert!(Arc::ptr_eq(&img.pixels().inner, &view_a.inner));
    assert!(Arc::ptr_eq(&img.pixels().inner, &view_b.inner));
    assert_ne!(img.pixels().id, view_a.id);
    assert_ne!(img.pixels().id, view_b.id);
    assert_ne!(view_a.id, view_b.id);
    assert!(!Arc::ptr_eq(&img.pixels().source, &view_a.source));
    assert!(!Arc::ptr_eq(&view_a.source, &view_b.source));

    let base_probe = WakeProbe::new(&img.pixels().source);
    let probe_a = WakeProbe::new(&view_a.source);
    let probe_b = WakeProbe::new(&view_b.source);

    let mut atlas = ImageAtlas::default();
    let (p_base0, next_base0) = atlas.place_at(img.pixels(), [4.0, 4.0], Some(0.0)).unwrap();
    let (p_a0, next_a0) = atlas.place_at(&view_a, [4.0, 4.0], Some(0.0)).unwrap();
    let (p_b0, next_b0) = atlas.place_at(&view_b, [4.0, 4.0], Some(0.0)).unwrap();
    assert_eq!(pixel_at(&atlas, p_base0), colors[0]);
    assert_eq!(next_base0, Some(1.0));
    assert_eq!(pixel_at(&atlas, p_a0), colors[2]);
    assert_eq!(next_a0, None);
    assert_eq!(pixel_at(&atlas, p_b0), colors[0]);
    assert_eq!(next_b0, Some(0.5)); // 1.0 / 2.0x

    // Advance atlas clock by 1.2s: base is at frame 1 (1.2s), view_a stays frozen at frame 2,
    // view_b is at frame 2 (2.4s).
    let (p_base1, _) = atlas.place_at(img.pixels(), [4.0, 4.0], Some(1.2)).unwrap();
    let (p_a1, next_a1) = atlas.place_at(&view_a, [4.0, 4.0], Some(1.2)).unwrap();
    let (p_b1, _) = atlas.place_at(&view_b, [4.0, 4.0], Some(1.2)).unwrap();
    assert_eq!(pixel_at(&atlas, p_base1), colors[1]);
    assert_eq!(pixel_at(&atlas, p_a1), colors[2]);
    assert_eq!(next_a1, None);
    assert_eq!(pixel_at(&atlas, p_b1), colors[2]);

    // Stepping view_a wakes ONLY view_a.source.
    ctrl_a.step(1);
    assert_eq!(probe_a.reset(), 1);
    assert_eq!(base_probe.count(), 0);
    assert_eq!(probe_b.count(), 0);
    let (p_a2, next_a2) = atlas.place_at(&view_a, [4.0, 4.0], Some(1.2)).unwrap();
    assert_eq!(pixel_at(&atlas, p_a2), colors[3]);
    assert_eq!(next_a2, None);
}

#[test]
fn pre_decode_transport_honored_on_first_frame_and_wakes_on_finish() {
    let img = pending_image(7);
    let colors = [[255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255]];

    let ctrl_frame = AnimationControl::new();
    ctrl_frame.pause();
    ctrl_frame.seek_frame(2);
    let view_frame = img.controlled(&ctrl_frame);

    let ctrl_seek = AnimationControl::new();
    ctrl_seek.pause();
    ctrl_seek.seek(1.5);
    let view_seek = img.controlled(&ctrl_seek);

    let ctrl_step = AnimationControl::new();
    ctrl_step.step(-1); // looping default -> wraps to final frame once decoded
    let view_step = img.controlled(&ctrl_step);

    assert_eq!(ctrl_frame.current_frame(), 2);
    assert_eq!(ctrl_seek.time(), 1.5);

    let probe_frame = WakeProbe::new(&view_frame.source);
    let probe_seek = WakeProbe::new(&view_seek.source);
    let probe_step = WakeProbe::new(&view_step.source);

    img.finish(Ok::<_, ImageError>(eager_decoded(
        &colors,
        vec![1.0, 2.0, 3.0],
        ColorGamut::Srgb,
    )));

    // Async decode completion wakes every derived source.
    assert_eq!(probe_frame.count(), 1);
    assert_eq!(probe_seek.count(), 1);
    assert_eq!(probe_step.count(), 1);

    // Metadata-aware queries resolve immediately before any atlas draw.
    assert_eq!(ctrl_frame.current_frame(), 2);
    assert_eq!(ctrl_frame.time(), 2.0);
    assert_eq!(ctrl_seek.current_frame(), 1);
    assert_eq!(ctrl_seek.time(), 1.5);
    assert_eq!(ctrl_step.current_frame(), 2);
    assert!(!ctrl_step.is_playing());

    // First rendered frame shows exact target with zero 1-frame flash and zero idle wake.
    let mut atlas = ImageAtlas::default();
    let (pf, nf) = atlas.place_at(&view_frame, [4.0, 4.0], Some(10.0)).unwrap();
    let (ps, ns) = atlas.place_at(&view_seek, [4.0, 4.0], Some(10.0)).unwrap();
    let (pt, nt) = atlas.place_at(&view_step, [4.0, 4.0], Some(10.0)).unwrap();
    assert_eq!(pixel_at(&atlas, pf), colors[2]);
    assert_eq!(nf, None);
    assert_eq!(pixel_at(&atlas, ps), colors[1]);
    assert_eq!(ns, None);
    assert_eq!(pixel_at(&atlas, pt), colors[2]);
    assert_eq!(nt, None);
}

#[test]
fn pause_resume_and_non_looping_end_yield_zero_idle_wakes() {
    let img = pending_image(8);
    let colors = [[255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255]];
    img.finish(Ok::<_, ImageError>(eager_decoded(
        &colors,
        vec![1.0, 2.0, 3.0],
        ColorGamut::Srgb,
    )));

    let ctrl = AnimationControl::new();
    let view = img.controlled(&ctrl);
    let mut atlas = ImageAtlas::default();

    let (p0, n0) = atlas.place_at(&view, [4.0, 4.0], Some(0.0)).unwrap();
    assert_eq!(pixel_at(&atlas, p0), colors[0]);
    assert_eq!(n0, Some(1.0));

    let (p1, n1) = atlas.place_at(&view, [4.0, 4.0], Some(1.2)).unwrap();
    assert_eq!(pixel_at(&atlas, p1), colors[1]);
    assert!((n1.unwrap() - 2.0).abs() < 1e-9);
    assert_eq!(ctrl.current_frame(), 1);

    ctrl.pause();
    assert!(!ctrl.is_playing());
    let paused_t = ctrl.time();
    assert!(paused_t >= 1.2 && paused_t < 1.9);

    let (pp, np) = atlas.place_at(&view, [4.0, 4.0], Some(50.0)).unwrap();
    assert_eq!(pixel_at(&atlas, pp), colors[1]);
    assert_eq!(np, None);

    // Resume from paused position; anchors on the woken paint.
    ctrl.play();
    assert!(ctrl.is_playing());
    let (pr, nr) = atlas.place_at(&view, [4.0, 4.0], Some(50.0)).unwrap();
    assert_eq!(pixel_at(&atlas, pr), colors[1]);
    assert!(nr.is_some());

    // Non-looping play holds cleanly on the final frame with next == None.
    ctrl.set_looping(false);
    ctrl.seek_frame(0);
    let (_, n_f0) = atlas.place_at(&view, [4.0, 4.0], Some(100.0)).unwrap();
    assert_eq!(n_f0, Some(101.0));
    let (pf1, n_f1) = atlas.place_at(&view, [4.0, 4.0], Some(101.5)).unwrap();
    assert_eq!(pixel_at(&atlas, pf1), colors[1]);
    assert_eq!(n_f1, Some(102.0));
    let (pf2, n_f2) = atlas.place_at(&view, [4.0, 4.0], Some(102.2)).unwrap();
    assert_eq!(pixel_at(&atlas, pf2), colors[2]);
    assert_eq!(n_f2, None, "final frame of non-looping clip schedules zero wakeups");

    // Past duration transitions to ended (`is_playing() == false`, `time() == duration`).
    let (pend, n_end) = atlas.place_at(&view, [4.0, 4.0], Some(110.0)).unwrap();
    assert_eq!(pixel_at(&atlas, pend), colors[2]);
    assert_eq!(n_end, None);
    assert!(!ctrl.is_playing());
    assert_eq!(ctrl.time(), 3.0);
    assert_eq!(ctrl.current_frame(), 2);

    // `play()` from ended restarts at frame 0.
    ctrl.play();
    assert!(ctrl.is_playing());
    let (prestart, n_restart) = atlas.place_at(&view, [4.0, 4.0], Some(120.0)).unwrap();
    assert_eq!(pixel_at(&atlas, prestart), colors[0]);
    assert_eq!(n_restart, Some(121.0));

    // `seek()` from ended pauses at the sought position rather than restarting playback.
    let _ = atlas.place_at(&view, [4.0, 4.0], Some(130.0)).unwrap();
    assert!(!ctrl.is_playing());
    ctrl.seek(0.5);
    assert!(!ctrl.is_playing());
    assert_eq!(ctrl.current_frame(), 0);
    assert_eq!(ctrl.time(), 0.5);
}

#[test]
fn rate_scaling_and_mid_playback_rate_change() {
    let img = pending_image(9);
    let colors = [
        [255, 0, 0, 255],
        [0, 255, 0, 255],
        [0, 0, 255, 255],
        [255, 255, 0, 255],
    ];
    img.finish(Ok::<_, ImageError>(eager_decoded(
        &colors,
        vec![2.0, 4.0, 6.0, 8.0],
        ColorGamut::Srgb,
    )));

    let ctrl = AnimationControl::new();
    ctrl.set_rate(0.5);
    let view = img.controlled(&ctrl);
    let mut atlas = ImageAtlas::default();

    let (p0, n0) = atlas.place_at(&view, [4.0, 4.0], Some(0.0)).unwrap();
    assert_eq!(pixel_at(&atlas, p0), colors[0]);
    assert!((n0.unwrap() - 4.0).abs() < 1e-9); // 2.0 / 0.5x = 4.0s

    // At clock = 2.0s and 0.5x -> media time = 1.0s (still frame 0).
    let (p1, _) = atlas.place_at(&view, [4.0, 4.0], Some(2.0)).unwrap();
    assert_eq!(pixel_at(&atlas, p1), colors[0]);

    // Switch to 2.0x mid-playback at media time ~1.0s; advancing 1.5s clock adds 3.0s media -> ~4.0s (frame 2).
    ctrl.set_rate(2.0);
    let (p2, _) = atlas.place_at(&view, [4.0, 4.0], Some(3.75)).unwrap();
    assert_eq!(pixel_at(&atlas, p2), colors[2]); // 1.0 + 1.75 * 2.0 = 4.5s -> frame 2
}

#[test]
fn seek_seek_frame_and_step_wrapping_clamping_and_extremes() {
    let img = pending_image(10);
    let colors = [
        [255, 0, 0, 255],
        [0, 255, 0, 255],
        [0, 0, 255, 255],
        [255, 255, 0, 255],
    ];
    img.finish(Ok::<_, ImageError>(eager_decoded(
        &colors,
        vec![0.1, 0.3, 0.6, 1.0],
        ColorGamut::Srgb,
    )));

    let ctrl = AnimationControl::new();
    ctrl.pause();
    let view = img.controlled(&ctrl);
    let probe = WakeProbe::new(&view.source);

    ctrl.seek(f64::NAN);
    assert_eq!(probe.count(), 0);
    assert_eq!(ctrl.time(), 0.0);

    ctrl.seek(-5.0);
    assert_eq!(ctrl.time(), 0.0);
    assert_eq!(ctrl.current_frame(), 0);

    ctrl.seek(999.0);
    assert_eq!(ctrl.time(), 1.0);
    assert_eq!(ctrl.current_frame(), 3);

    ctrl.seek_frame(2);
    assert_eq!(ctrl.current_frame(), 2);
    assert_eq!(ctrl.time(), 0.3);

    ctrl.seek_frame(99);
    assert_eq!(ctrl.current_frame(), 3);
    assert_eq!(ctrl.time(), 0.6);

    // Looping wraps on positive and negative arbitrary deltas.
    ctrl.set_looping(true);
    ctrl.step(1);
    assert_eq!(ctrl.current_frame(), 0);
    ctrl.step(-1);
    assert_eq!(ctrl.current_frame(), 3);
    ctrl.step(6);
    assert_eq!(ctrl.current_frame(), 1);
    ctrl.step(-7);
    assert_eq!(ctrl.current_frame(), 2);

    // Repeated no-op step(0) while paused on a pinned frame does not wake.
    let _ = probe.reset();
    ctrl.step(0);
    assert_eq!(probe.count(), 0);

    // Non-looping clamps cleanly including isize::MIN / isize::MAX without overflow.
    ctrl.set_looping(false);
    ctrl.step(isize::MAX);
    assert_eq!(ctrl.current_frame(), 3);
    ctrl.step(1);
    assert_eq!(ctrl.current_frame(), 3);
    ctrl.step(isize::MIN);
    assert_eq!(ctrl.current_frame(), 0);
    ctrl.step(-1);
    assert_eq!(ctrl.current_frame(), 0);

    // `place_at(..., None)` renders the controlled paused frame cleanly.
    ctrl.seek_frame(1);
    let mut atlas = ImageAtlas::default();
    let placed = atlas.place(&view, [4.0, 4.0]).unwrap();
    assert_eq!(pixel_at(&atlas, placed), colors[1]);
}

#[test]
fn stream_motion_paused_view_holds_atlas_slot_without_thrashing_stream() {
    let cache = ImageCache::new(Arc::new(|| {}));
    // Width 1100 > IMAGE_ATLAS_SIZE (1024) gives each view its own standalone page so we can also
    // test evicting the controlled view while the base view remains live.
    let (w, h) = (1100u32, 4u32);
    let n_px = (w * h) as usize;
    let gif = encode_solid_gif(
        w,
        h,
        &[([255, 0, 0, 255], 1000), ([0, 255, 0, 255], 1000), ([0, 0, 255, 255], 1000)],
    );
    let img = cache.load_with_limits(gif, ImageLimits::new().with_stream_animations_over(0));
    assert_eq!(img.wait(), Ok([w, h]));
    let stream = match img.decoded().unwrap().unwrap().motion.as_deref().unwrap() {
        Motion::Stream(s) => Arc::clone(s),
        Motion::Eager(_) => panic!("expected streamed animation"),
    };

    // Deterministically seed frame 1 (green).
    let green = Arc::from(mip_chain_eager(w, h, &[0, 255, 0, 255].repeat(n_px)).unwrap());
    drop(stream.test_step(SlotEvent::Request { target: 1, wake: false }));
    assert_eq!(stream.begin(0), BeginDecision::Decode { target: 1 });
    drop(stream.finish(0, FinishOutcome::Frame { index: 1, mips: green, reached_target: true }));

    let ctrl = AnimationControl::new();
    ctrl.pause();
    ctrl.seek_frame(1);
    let view = img.controlled(&ctrl);

    let mut atlas = ImageAtlas::default();
    let drawn = [w as f32, h as f32];
    // Anchor base view on page 0 at t = 0.0 while frame 1 is already cached (zero worker spawn).
    let (pb0, _) = atlas.place_at(img.pixels(), drawn, Some(0.0)).unwrap();
    let (pv, nv) = atlas.place_at(&view, drawn, Some(0.0)).unwrap();
    assert_ne!(pv.page, pb0.page, "each standalone view gets its own page");
    assert_eq!(pixel_at(&atlas, pv), [0, 255, 0, 255]);
    assert_eq!(nv, None);

    // Seed frame 2 (blue) and advance the uncontrolled view to t = 2.5 (frame 2; next prefetch is
    // frame 0, so zero worker decode is enqueued).
    let blue = Arc::from(mip_chain_eager(w, h, &[0, 0, 255, 255].repeat(n_px)).unwrap());
    drop(stream.test_step(SlotEvent::Request { target: 2, wake: false }));
    assert_eq!(stream.begin(0), BeginDecision::Decode { target: 2 });
    drop(stream.finish(0, FinishOutcome::Frame { index: 2, mips: blue, reached_target: true }));

    let (pb, _) = atlas.place_at(img.pixels(), drawn, Some(2.5)).unwrap();
    assert_eq!(pixel_at(&atlas, pb), [0, 0, 255, 255]);
    let slot_before = stream.test_slot();
    assert_eq!(slot_before.2, Phase::Idle);
    assert_eq!(slot_before.3, Some(2));
    assert_eq!(slot_before.4, None);

    // Repainting the paused controlled view MUST keep green intact, return next == None, and not
    // touch StreamMotion's SlotState or enqueue any rewind decode.
    let (pv2, nv2) = atlas.place_at(&view, drawn, Some(2.5)).unwrap();
    assert_eq!(pixel_at(&atlas, pv2), [0, 255, 0, 255]);
    assert_eq!(nv2, None);
    assert_eq!(stream.test_slot(), slot_before);

    // Evicting `view`'s standalone page at rest while `img.pixels()` stays shown does NOT trim
    // the shared stream.
    let gen_before = stream.test_slot().0;
    atlas.end_frame();
    let _pb_keep = atlas.place_at(img.pixels(), drawn, Some(2.5)).unwrap();
    atlas.end_frame();
    atlas.rest();
    assert!(!atlas.has_slot(&view, 0), "unshown controlled standalone slot evicted at rest");
    assert!(atlas.has_slot(img.pixels(), 0), "base view slot stays live");
    assert_eq!(stream.test_slot().0, gen_before, "stream stays alive while base view still holds a slot");

    // Evicting the remaining view via `clear()` trims the stream cleanly.
    assert!(atlas.clear());
    assert_eq!(stream.test_slot().0, gen_before + 1);
}

#[test]
fn stream_motion_controlled_step_wakes_only_waiting_source_and_gpu_fallback_wakes_all() {
    let cache = ImageCache::new(Arc::new(|| {}));
    let gif = encode_solid_gif(
        8,
        8,
        &[([255, 0, 0, 255], 1000), ([0, 255, 0, 255], 1000), ([0, 0, 255, 255], 1000)],
    );
    let img = cache.load_with_limits(gif, ImageLimits::new().with_stream_animations_over(0));
    assert_eq!(img.wait(), Ok([8, 8]));
    let stream = match img.decoded().unwrap().unwrap().motion.as_deref().unwrap() {
        Motion::Stream(s) => Arc::clone(s),
        Motion::Eager(_) => panic!("expected streamed animation"),
    };

    // Hold worker state in `Decoding` for frame 2 BEFORE requesting so `select_target` records
    // `view_b` as a waiter without racing the background `rune-anim` thread!
    drop(stream.test_step(SlotEvent::Request { target: 2, wake: false }));
    assert_eq!(stream.begin(0), BeginDecision::Decode { target: 2 });

    let ctrl_b = AnimationControl::new();
    ctrl_b.pause();
    let view_b = img.controlled(&ctrl_b);

    let ctrl_c = AnimationControl::new();
    ctrl_c.pause();
    let view_c = img.controlled(&ctrl_c);

    let mut atlas = ImageAtlas::default();
    // Upload frame 0 (red) to view_b first.
    let (pb0, _) = atlas.place_at(&view_b, [8.0, 8.0], Some(0.0)).unwrap();
    assert_eq!(pixel_at(&atlas, pb0), [255, 0, 0, 255]);

    let probe_base = WakeProbe::new(&img.pixels().source);
    let probe_b = WakeProbe::new(&view_b.source);
    let probe_c = WakeProbe::new(&view_c.source);

    // Step view_b to uncached frame 2 (currently in-flight): keeps red while upgrading wake=true.
    ctrl_b.seek_frame(2);
    let _ = probe_b.reset();
    let (pb_wait, nb_wait) = atlas.place_at(&view_b, [8.0, 8.0], Some(0.0)).unwrap();
    assert_eq!(pixel_at(&atlas, pb_wait), [255, 0, 0, 255]);
    assert_eq!(nb_wait, None);

    // Completing frame 2 wakes ONLY view_b (not base, not paused view_c).
    let blue = Arc::from(mip_chain_eager(8, 8, &[0, 0, 255, 255].repeat(64)).unwrap());
    let fx = stream.finish(0, FinishOutcome::Frame { index: 2, mips: blue, reached_target: true });
    assert!(!fx.is_empty());
    stream.notify();
    assert_eq!(probe_b.reset(), 1);
    assert_eq!(probe_base.count(), 0);
    assert_eq!(probe_c.count(), 0);

    // Repainting view_b now uploads frame 2 (blue).
    let (pb_done, nb_done) = atlas.place_at(&view_b, [8.0, 8.0], Some(0.0)).unwrap();
    assert_eq!(pixel_at(&atlas, pb_done), [0, 0, 255, 255]);
    assert_eq!(nb_done, None);

    // Backing::Gpu reconstruction fallback wakes both base and derived sources.
    let mut gpu_atlas = ImageAtlas::default();
    gpu_atlas.set_backing(Backing::Gpu);
    let (pg, _) = gpu_atlas.place_at(&view_b, [8.0, 8.0], Some(0.0)).unwrap();
    // Drain the initial full-slot pending snapshot first so `force_full` reconstructs from the live slot after `trim()`.
    let mut initial_px = None;
    gpu_atlas.drain_page_uploads(pg.page, false, |_, _, _, _, bytes| initial_px = Some(bytes[..4].to_vec()));
    assert_eq!(initial_px.as_deref(), Some(&[0, 0, 255, 255][..]));
    stream.trim();
    let mut fallback_px = None;
    gpu_atlas.drain_page_uploads(pg.page, true, |_, _, _, _, bytes| fallback_px = Some(bytes[..4].to_vec()));
    assert_eq!(fallback_px.as_deref(), Some(&[255, 0, 0, 255][..]));
    assert_eq!(probe_b.reset(), 1);
    assert_eq!(probe_base.reset(), 1);
    assert_eq!(probe_c.reset(), 1);
}

#[test]
fn frame_rgba_eager_streamed_native_display_p3_and_unpremultiply() {
    // Pending & error return None.
    assert_eq!(pending_image(11).frame_rgba(0), None);
    let err = pending_image(12);
    err.finish(Err(ImageError("bad".into())));
    assert_eq!(err.frame_rgba(0), None);

    // Still image: opaque pass-through, translucent un-premultiply, transparent zeroed RGB.
    let still = pending_image(13);
    still.finish(mip_chain(
        3,
        1,
        &[
            12, 34, 56, 255,
            255, 255, 255, 128,
            200, 100, 50, 0,
        ],
    ));
    assert_eq!(
        still.frame_rgba(0),
        Some(FrameRgba {
            width: 3,
            height: 1,
            rgba: vec![
                12, 34, 56, 255,
                255, 255, 255, 128,
                0, 0, 0, 0,
            ],
            gamut: ColorGamut::Srgb,
        })
    );
    assert_eq!(still.frame_rgba(1), None);

    // 3-frame Display P3 APNG (PNG3 cICP [12, 13, 0, 1]).
    let f0 = [[200, 120, 60, 255], [255, 255, 255, 128], [99, 88, 77, 0]];
    let f1 = [[30, 200, 220, 255], [0, 255, 0, 255], [10, 20, 30, 0]];
    let f2 = [[255, 0, 0, 255], [40, 80, 240, 255], [255, 255, 255, 255]];
    let p3_apng = encode_rgba_apng(
        3,
        1,
        &[(&f0, 1, 10), (&f1, 1, 10), (&f2, 1, 10)],
        Some([12, 13, 0, 1]),
    );

    let cache = ImageCache::new(Arc::new(|| {}));
    let eager = cache.load(p3_apng.clone());
    assert_eq!(eager.wait(), Ok([3, 1]));
    assert_eq!(eager.gamut(), ColorGamut::DisplayP3);
    assert_eq!(eager.frame_count(), 3);

    // frame_rgba preserves native Display P3 without clipping, unlike to_rgba().
    let r0 = eager.frame_rgba(0).unwrap();
    let r1 = eager.frame_rgba(1).unwrap();
    let r2 = eager.frame_rgba(2).unwrap();
    assert_eq!(r0.gamut, ColorGamut::DisplayP3);
    assert_eq!(r1.gamut, ColorGamut::DisplayP3);
    assert_eq!(r2.gamut, ColorGamut::DisplayP3);
    assert_eq!(r0.rgba, vec![200, 120, 60, 255, 255, 255, 255, 128, 0, 0, 0, 0]);
    assert_eq!(r1.rgba, vec![30, 200, 220, 255, 0, 255, 0, 255, 0, 0, 0, 0]);
    assert_eq!(r2.rgba, vec![255, 0, 0, 255, 40, 80, 240, 255, 255, 255, 255, 255]);
    assert_eq!(eager.frame_rgba(3), None);
    let clamped_srgb = eager.to_rgba().unwrap().2;
    assert_ne!(&clamped_srgb[0..4], &r0.rgba[0..4], "to_rgba converts Display P3 to sRGB");

    // Streamed Display P3 APNG: frame 1 cached (fast path), frame 2 uncached (isolated decode).
    let streamed = cache.load_with_limits(
        p3_apng,
        ImageLimits::new().with_stream_animations_over(0),
    );
    assert_eq!(streamed.wait(), Ok([3, 1]));
    assert_eq!(streamed.gamut(), ColorGamut::DisplayP3);
    let stream = match streamed.decoded().unwrap().unwrap().motion.as_deref().unwrap() {
        Motion::Stream(s) => Arc::clone(s),
        Motion::Eager(_) => panic!("expected streamed APNG"),
    };

    // Seed frame 1 in `next` slot; leave frame 2 uncached.
    let f1_mips = Arc::from(mip_chain_eager(3, 1, &r1.rgba).unwrap());
    drop(stream.test_step(SlotEvent::Request { target: 1, wake: false }));
    assert_eq!(stream.begin(0), BeginDecision::Decode { target: 1 });
    drop(stream.finish(0, FinishOutcome::Frame { index: 1, mips: f1_mips, reached_target: true }));

    let slot_before = stream.test_slot();
    assert_eq!(streamed.frame_rgba(0), Some(r0));
    assert_eq!(streamed.frame_rgba(1), Some(r1));
    assert_eq!(streamed.frame_rgba(2), Some(r2));
    assert_eq!(streamed.frame_rgba(3), None);
    assert_eq!(
        stream.test_slot(),
        slot_before,
        "frame_rgba must never mutate or perturb live StreamMotion SlotState"
    );

    // Scaled streamed animation returns downsampled frame dimensions on demand.
    let gif = encode_solid_gif(8, 8, &[([255, 0, 0, 255], 100), ([0, 255, 0, 255], 100)]);
    let scaled = cache.load_scaled_with_limits(
        gif,
        4.0,
        1.0,
        ImageLimits::new().with_stream_animations_over(0),
    );
    assert_eq!(scaled.wait(), Ok([4, 4]));
    let sf1 = scaled.frame_rgba(1).unwrap();
    assert_eq!((sf1.width, sf1.height, sf1.gamut), (4, 4, ColorGamut::Srgb));
    assert_eq!(sf1.rgba, [0, 255, 0, 255].repeat(16));
}