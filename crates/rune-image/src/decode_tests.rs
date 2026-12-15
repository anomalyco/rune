use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use super::*;

// The crate's `image` module shadows the `image` crate that `use super::*` brings in.
use ::image;
use crate::decode::decode_with_limits_alive;

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
static WORKER_BARRIER_LOCK: Mutex<()> = Mutex::new(());

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
struct DropSignal(Option<mpsc::Sender<()>>);

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
impl Drop for DropSignal {
    fn drop(&mut self) {
        if let Some(tx) = self.0.take() {
            tx.send(()).ok();
        }
    }
}

/// Occupies every decoder worker slot deterministically so subsequent jobs sit in `DECODING`.
/// Retries if another parallel test temporarily holds a worker waiting on the queue.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
struct BlockedDecoders {
    _serial: std::sync::MutexGuard<'static, ()>,
    _handles: Vec<Image>,
    releases: Vec<mpsc::Sender<()>>,
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
impl BlockedDecoders {
    fn acquire() -> Self {
        let serial = WORKER_BARRIER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let most = DECODERS.min(std::thread::available_parallelism().map_or(1, |n| n.get()));
        let cache = ImageCache::new(Arc::new(|| {}));
        for attempt in 0u8..100 {
            let (started_tx, started_rx) = mpsc::channel();
            let mut releases = Vec::with_capacity(most);
            let mut handles = Vec::with_capacity(most);
            for i in 0..most {
                let (rel_tx, rel_rx) = mpsc::channel();
                let stx = started_tx.clone();
                let mut id = [0u8; 32];
                id[0] = 0xB0;
                id[1] = attempt;
                id[2] = i as u8;
                let img = cache.request(
                    id,
                    Input::Hook(Box::new(move || {
                        stx.send(()).ok();
                        rel_rx.recv().ok();
                        mip_chain(1, 1, &[0, 0, 0, 255]).map_err(DecodeFailure::from)
                    })),
                );
                releases.push(rel_tx);
                handles.push(img);
            }
            drop(started_tx);
            let mut all_started = true;
            for _ in 0..most {
                if started_rx.recv_timeout(Duration::from_millis(50)).is_err() {
                    all_started = false;
                    break;
                }
            }
            if all_started {
                crate::decode::reset_aging_if_empty_for_test();
                return Self { _serial: serial, _handles: handles, releases };
            }
            for tx in releases {
                tx.send(()).ok();
            }
            for handle in handles {
                handle.wait().ok();
            }
            std::thread::yield_now();
        }
        panic!("could not occupy all {most} decoder workers");
    }

    fn release(mut self) {
        for tx in self.releases.drain(..) {
            tx.send(()).ok();
        }
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
impl Drop for BlockedDecoders {
    fn drop(&mut self) {
        for tx in self.releases.drain(..) {
            tx.send(()).ok();
        }
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn encode_gif_frames(width: u32, height: u32, colors: &[[u8; 4]]) -> Vec<u8> {
    let mut gif = Vec::new();
    let mut enc = image::codecs::gif::GifEncoder::new(&mut gif);
    let delay = image::Delay::from_numer_denom_ms(100, 1);
    for &color in colors {
        let frame = image::Frame::from_parts(
            image::RgbaImage::from_pixel(width, height, image::Rgba(color)),
            0,
            0,
            delay,
        );
        enc.encode_frame(frame).unwrap();
    }
    drop(enc);
    gif
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn encode_two_frame_apng(width: u32, height: u32) -> Vec<u8> {
    let make_png = |rgba: [u8; 4]| {
        let mut out = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(width, height, image::Rgba(rgba))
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
    let fctl = |seq: u32| {
        let mut b = Vec::with_capacity(26);
        b.extend_from_slice(&seq.to_be_bytes());
        b.extend_from_slice(&width.to_be_bytes());
        b.extend_from_slice(&height.to_be_bytes());
        b.extend_from_slice(&0u32.to_be_bytes());
        b.extend_from_slice(&0u32.to_be_bytes());
        b.extend_from_slice(&100u16.to_be_bytes());
        b.extend_from_slice(&1000u16.to_be_bytes());
        b.push(0);
        b.push(0);
        b
    };
    let p0 = png_chunks(&make_png([0, 255, 0, 255]));
    let p1 = png_chunks(&make_png([0, 0, 255, 255]));
    let mut apng = b"\x89PNG\r\n\x1a\n".to_vec();
    let ihdr = &p0.iter().find(|(k, _)| k == b"IHDR").unwrap().1;
    push_chunk(&mut apng, b"IHDR", ihdr);
    push_chunk(&mut apng, b"acTL", &[0, 0, 0, 2, 0, 0, 0, 0]);
    push_chunk(&mut apng, b"fcTL", &fctl(0));
    for (k, body) in &p0 {
        if k == b"IDAT" {
            push_chunk(&mut apng, b"IDAT", body);
        }
    }
    push_chunk(&mut apng, b"fcTL", &fctl(1));
    let mut seq = 2u32;
    for (k, body) in &p1 {
        if k == b"IDAT" {
            let mut fdat = Vec::with_capacity(4 + body.len());
            fdat.extend_from_slice(&seq.to_be_bytes());
            fdat.extend_from_slice(body);
            push_chunk(&mut apng, b"fdAT", &fdat);
            seq += 1;
        }
    }
    push_chunk(&mut apng, b"IEND", &[]);
    apng
}

fn exact_mip_bytes(mips: &crate::MipChain) -> usize {
    mips.materialized_bytes()
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn decoded_bytes_and_is_animated_for_pending_error_still_and_scaled() {
    let cache = ImageCache::new(Arc::new(|| {}));

    // Pending image reports 0 bytes and not animated until decode completes.
    let (release, gate) = mpsc::channel();
    let pending = cache.request(
        [0xA1; 32],
        Input::Gated(Box::new(Input::Rgba(4, 4, vec![255; 4 * 4 * 4].into())), gate),
    );
    assert_eq!(pending.decoded_bytes(), 0);
    assert!(!pending.is_animated());
    release.send(()).unwrap();
    assert_eq!(pending.wait(), Ok([4, 4]));
    // Initially mip 0 only: 4x4 * 4 = 64 bytes; materializing sub-mips reaches 84 bytes.
    assert_eq!(pending.decoded_bytes(), 64);
    assert_eq!(pending.with_mip(1, |w, h, _| (w, h)), Some((2, 2)));
    assert_eq!(pending.decoded_bytes(), 84);
    assert!(!pending.is_animated());

    // Decode error reports 0 bytes and not animated.
    let bad = cache.load(b"not an image".as_slice());
    assert!(bad.wait().is_err());
    assert_eq!(bad.decoded_bytes(), 0);
    assert!(!bad.is_animated());

    // Still PNG reports exact mip-chain bytes and deduplicates by id.
    let mut png = Vec::new();
    image::RgbaImage::from_pixel(16, 8, image::Rgba([20, 40, 60, 255]))
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    let still_a = cache.load(png.clone());
    let still_b = cache.load(png);
    assert_eq!(still_a.id(), still_b.id());
    assert_eq!(still_a.wait(), Ok([16, 8]));
    assert_eq!(still_a.decoded_bytes(), 16 * 8 * 4);
    assert_eq!(still_b.decoded_bytes(), 16 * 8 * 4);
    assert_eq!(still_a.with_mip(1, |w, h, _| (w, h)), Some((8, 4)));
    let expected = exact_mip_bytes(&still_a.decoded().unwrap().unwrap().mips);
    assert!(expected > 16 * 8 * 4);
    assert_eq!(still_a.decoded_bytes(), expected);
    assert_eq!(still_b.decoded_bytes(), expected);
    assert!(!still_a.is_animated());

    // Single-frame GIF is not animated.
    let one_frame_gif = encode_gif_frames(8, 8, &[[255, 0, 0, 255]]);
    let gif_still = cache.load(one_frame_gif);
    assert_eq!(gif_still.wait(), Ok([8, 8]));
    assert!(!gif_still.is_animated());
    assert_eq!(gif_still.decoded_bytes(), exact_mip_bytes(&gif_still.decoded().unwrap().unwrap().mips));

    // load_scaled of an animated GIF decodes only frame 0 still.
    let anim_gif = encode_gif_frames(64, 32, &[[255, 0, 0, 255], [0, 0, 255, 255]]);
    let scaled = cache.load_scaled(anim_gif, 16.0, 1.0);
    assert_eq!(scaled.wait(), Ok([16, 8]));
    assert!(!scaled.is_animated());
    assert_eq!(scaled.decoded_bytes(), exact_mip_bytes(&scaled.decoded().unwrap().unwrap().mips));

    #[cfg(feature = "svg")]
    {
        const SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="4"><rect width="8" height="4" fill="#123456"/></svg>"##;
        let svg = cache.load(SVG);
        assert_eq!(svg.wait(), Ok([16, 8]));
        assert!(!svg.is_animated());
        assert_eq!(svg.decoded_bytes(), exact_mip_bytes(&svg.decoded().unwrap().unwrap().mips));
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn decoded_bytes_and_is_animated_for_animations_and_budget_fallback() {
    let cache = ImageCache::new(Arc::new(|| {}));

    // Three-frame animated GIF keeps all three frames' mip chains.
    let gif = encode_gif_frames(16, 8, &[[255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255]]);
    let anim_gif = cache.load(gif.clone());
    assert_eq!(anim_gif.wait(), Ok([16, 8]));
    assert!(anim_gif.is_animated());
    let frame0_bytes = exact_mip_bytes(&anim_gif.decoded().unwrap().unwrap().mips);
    assert_eq!(anim_gif.decoded_bytes(), frame0_bytes * 3);

    // Two-frame APNG reports animated and exact combined mip bytes.
    let apng = encode_two_frame_apng(16, 8);
    let anim_apng = cache.load(apng);
    assert_eq!(anim_apng.wait(), Ok([16, 8]));
    assert!(anim_apng.is_animated());
    let apng_frame0 = exact_mip_bytes(&anim_apng.decoded().unwrap().unwrap().mips);
    assert_eq!(anim_apng.decoded_bytes(), apng_frame0 * 2);

    // Tight max_alloc budget that fits one frame (16*8*4 = 512) but not two frames
    // (2 * 16*8*16/3 = 1365) forces animation fallback to frame 0 still.
    let tight = ImageLimits::new().with_max_alloc(1024);
    let fell_back = cache.load_with_limits(gif, tight);
    assert_eq!(fell_back.wait(), Ok([16, 8]));
    assert!(!fell_back.is_animated(), "budget-capped animation must report not animated");
    assert_eq!(fell_back.decoded_bytes(), frame0_bytes, "still fallback retains only frame 0");
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn dropped_handle_skips_queued_decode_without_waking() {
    let blockers = BlockedDecoders::acquire();

    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_c = wakes.clone();
    let cache = ImageCache::new(Arc::new(move || {
        wakes_c.fetch_add(1, Ordering::SeqCst);
    }));

    let decode_ran = Arc::new(AtomicBool::new(false));
    let decode_ran_c = decode_ran.clone();
    let (dropped_tx, dropped_rx) = mpsc::channel();
    let guard = DropSignal(Some(dropped_tx));

    let img = cache.request(
        [0xD1; 32],
        Input::Hook(Box::new(move || {
            let _keep_guard = guard;
            decode_ran_c.store(true, Ordering::SeqCst);
            mip_chain(4, 4, &[255; 4 * 4 * 4]).map_err(DecodeFailure::from)
        })),
    );
    let weak = Arc::downgrade(img.state());
    drop(img);
    assert_eq!(weak.strong_count(), 0);

    blockers.release();

    // Wait until a worker pops and drops the skipped job.
    dropped_rx.recv_timeout(Duration::from_secs(5)).expect("worker did not drain skipped job");
    assert!(!decode_ran.load(Ordering::SeqCst), "dropped handle's queued job must not run decode");
    assert_eq!(wakes.load(Ordering::SeqCst), 0, "skipped job must not wake the window");
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn drawn_pixels_keep_queued_decode_alive_after_image_handle_drops() {
    let blockers = BlockedDecoders::acquire();

    let (wake_tx, wake_rx) = mpsc::channel();
    let cache = ImageCache::new(Arc::new(move || {
        wake_tx.send(()).ok();
    }));

    let img = cache.rgba(65, 64, [10, 20, 30, 255].repeat(65 * 64));
    let drawn = img.pixels().clone();
    drop(img);

    blockers.release();

    wake_rx.recv_timeout(Duration::from_secs(5)).expect("drawn Pixels must keep queued decode alive");
    assert_eq!(drawn.size(), (65, 64));
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn dropping_and_reloading_same_bytes_queues_fresh_decode_and_wakes_once() {
    let blockers = BlockedDecoders::acquire();

    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_c = wakes.clone();
    let cache = ImageCache::new(Arc::new(move || {
        wakes_c.fetch_add(1, Ordering::SeqCst);
    }));

    let mut png = Vec::new();
    image::RgbaImage::from_pixel(8, 4, image::Rgba([90, 120, 150, 255]))
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();

    let first = cache.load(png.clone());
    let first_weak = Arc::downgrade(first.state());
    drop(first);
    assert_eq!(first_weak.strong_count(), 0);

    let second = cache.load(png);
    blockers.release();

    assert_eq!(second.wait(), Ok([8, 4]));
    assert!(second.decoded_bytes() > 0);
    assert!(!second.is_animated());
    // Wait briefly for the waker call that follows Image::finish on the worker thread.
    let start = rune_core::time::now();
    while wakes.load(Ordering::SeqCst) == 0 && start.elapsed() < Duration::from_secs(5) {
        std::thread::yield_now();
    }
    assert_eq!(wakes.load(Ordering::SeqCst), 1, "only the surviving handle should wake the cache");
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn animation_decode_stops_between_frames_when_handle_drops() {
    let colors = [
        [255, 0, 0, 255],
        [0, 255, 0, 255],
        [0, 0, 255, 255],
        [255, 255, 0, 255],
        [0, 255, 255, 255],
        [255, 0, 255, 255],
        [128, 128, 128, 255],
        [255, 255, 255, 255],
    ];
    let gif = encode_gif_frames(16, 16, &colors);

    // Allow entry + frame 0 (3 checks: entry, before next, after next), then cancel before frame 1.
    let checks = AtomicUsize::new(0);
    let gif_arc: Arc<[u8]> = Arc::from(gif.as_slice());
    let outcome = animated::decode_with_limits(&gif_arc, None, ImageLimits::new(), &|| {
        checks.fetch_add(1, Ordering::SeqCst) < 3
    });
    assert!(matches!(outcome, animated::AnimatedDecode::Cancelled));
    let total_checks = checks.load(Ordering::SeqCst);
    assert!(total_checks <= 5, "should stop right after frame 0 instead of decoding all 8 frames (checks={total_checks})");

    // Through decode_with_limits_alive, cancellation must return None (never fall back to still).
    let checks2 = AtomicUsize::new(0);
    let res = decode_with_limits_alive(Arc::clone(&gif_arc), ImageLimits::new(), &|| {
        checks2.fetch_add(1, Ordering::SeqCst) < 4
    });
    assert!(res.is_none(), "cancelled animation must not fall back to still decode");

    // In-flight gated job whose handle drops before release skips the inner decode and wakes nothing.
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_c = wakes.clone();
    let cache = ImageCache::new(Arc::new(move || {
        wakes_c.fetch_add(1, Ordering::SeqCst);
    }));
    let (release, gate) = mpsc::channel();
    let inner_ran = Arc::new(AtomicBool::new(false));
    let inner_ran_c = inner_ran.clone();
    let (done_tx, done_rx) = mpsc::channel();
    let guard = DropSignal(Some(done_tx));
    let img = cache.request(
        [0xD2; 32],
        Input::Gated(
            Box::new(Input::Hook(Box::new(move || {
                let _keep_guard = guard;
                inner_ran_c.store(true, Ordering::SeqCst);
                mip_chain(4, 4, &[255; 4 * 4 * 4]).map_err(DecodeFailure::from)
            }))),
            gate,
        ),
    );
    drop(img);
    release.send(()).ok();
    done_rx.recv_timeout(Duration::from_secs(5)).expect("gated worker did not drop inner input");
    assert!(!inner_ran.load(Ordering::SeqCst), "dropped handle must not run inner decode after gate opens");
    assert_eq!(wakes.load(Ordering::SeqCst), 0, "cancelled in-flight decode must not wake the window");
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn decode_queue_pops_highest_recency_lifo_promotes_touched_skips_dead_and_ages() {
    use crate::decode::{DecodeQueue, DecodeWork, Job, JobTarget};

    let make_job = |state: &Arc<State>| -> DecodeWork {
        DecodeWork::Job(Job {
            target: JobTarget::Image(Arc::downgrade(state)),
            input: Input::Rgba(1, 1, vec![255, 255, 255, 255].into()),
            waker: Arc::new(|| {}),
            ktx2_register: None,
        })
    };

    let mut queue = DecodeQueue::new();
    let state_a = Arc::new(State::new([0xA1; 32], Pixels::new()));
    let state_b = Arc::new(State::new([0xB2; 32], Pixels::new()));
    let state_c = Arc::new(State::new([0xC3; 32], Pixels::new()));
    let state_dead = Arc::new(State::new([0xD4; 32], Pixels::new()));

    queue.push(make_job(&state_a));
    queue.push(make_job(&state_b));
    queue.push(make_job(&state_dead));
    queue.push(make_job(&state_c));
    drop(state_dead);

    // Without touching A, LIFO pops C first, pruning the dead job into `dead` and deferring
    // temporary strong `State` refs into `retired` for lock-free drop.
    let mut dead = Vec::new();
    let mut retired = Vec::new();
    let first = queue.pop_next(&mut dead, &mut retired).expect("pop C");
    assert_eq!(dead.len(), 1, "dead job must be pruned into caller-owned drop list");
    assert!(!retired.is_empty(), "temporary upgraded Arc<State> must defer drop to retired");
    retired.clear();
    match first {
        DecodeWork::Job(Job { target: JobTarget::Image(w), .. }) => {
            assert!(Arc::ptr_eq(&w.upgrade().unwrap(), &state_c), "newest job C must pop first");
        }
        _ => panic!("expected Image job C"),
    }

    // Re-requesting older state A bumps its epoch above B, promoting A ahead of B.
    state_a.touch_request_seq();
    let tail_state = Arc::new(State::new([0xE5; 32], Pixels::new()));
    queue.push(DecodeWork::PublishTail(Arc::downgrade(&tail_state)));

    // PublishTail takes priority over pending CPU decodes so finished images appear immediately.
    assert!(matches!(queue.pop_next(&mut dead, &mut retired), Some(DecodeWork::PublishTail(_))));
    retired.clear();

    // Next pop must be promoted A, followed by B.
    match queue.pop_next(&mut dead, &mut retired).expect("pop promoted A") {
        DecodeWork::Job(Job { target: JobTarget::Image(w), .. }) => {
            assert!(Arc::ptr_eq(&w.upgrade().unwrap(), &state_a), "touched job A must jump ahead of B");
        }
        _ => panic!("expected promoted Image job A"),
    }
    match queue.pop_next(&mut dead, &mut retired).expect("pop B") {
        DecodeWork::Job(Job { target: JobTarget::Image(w), .. }) => {
            assert!(Arc::ptr_eq(&w.upgrade().unwrap(), &state_b));
        }
        _ => panic!("expected Image job B"),
    }
    retired.clear();
    assert!(queue.pop_next(&mut dead, &mut retired).is_none());

    // Anti-starvation aging: on a fresh queue with 10 jobs (0..10), pops 1..=7 take LIFO newest
    // (9, 8, 7, 6, 5, 4, 3) and pop 8 takes the oldest live job (0).
    let mut aged_q = DecodeQueue::new();
    let states: Vec<Arc<State>> = (0u8..10)
        .map(|i| Arc::new(State::new([i; 32], Pixels::new())))
        .collect();
    for s in &states {
        aged_q.push(make_job(s));
    }
    let mut order = Vec::new();
    for _ in 0..8 {
        match aged_q.pop_next(&mut dead, &mut retired).expect("pop") {
            DecodeWork::Job(Job { target: JobTarget::Image(w), .. }) => {
                let s = w.upgrade().unwrap();
                let idx = states.iter().position(|x| Arc::ptr_eq(x, &s)).unwrap();
                order.push(idx);
            }
            _ => panic!("expected Image job"),
        }
        retired.clear();
    }
    assert_eq!(order, vec![9, 8, 7, 6, 5, 4, 3, 0], "every 8th pop must serve the oldest live job");
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn decode_workers_pop_newest_requested_job_first_across_scroll_burst() {
    let mut blockers = BlockedDecoders::acquire();
    let cache = ImageCache::new(Arc::new(|| {}));
    let started = Arc::new(Mutex::new(Vec::<u8>::new()));
    let (step_tx, step_rx) = mpsc::channel::<u8>();

    let make_hook = |tag: u8, started: Arc<Mutex<Vec<u8>>>, step_tx: mpsc::Sender<u8>, gate: mpsc::Receiver<()>| {
        Input::Hook(Box::new(move || {
            started.lock().unwrap().push(tag);
            step_tx.send(tag).ok();
            gate.recv().ok();
            mip_chain(1, 1, &[tag, 0, 0, 255]).map_err(DecodeFailure::from)
        }))
    };

    let (g1_tx, g1_rx) = mpsc::channel();
    let (g2_tx, g2_rx) = mpsc::channel();
    let (g3_tx, g3_rx) = mpsc::channel();
    let img_old = cache.request([0xF1; 32], make_hook(1, started.clone(), step_tx.clone(), g1_rx));
    let img_mid = cache.request([0xF2; 32], make_hook(2, started.clone(), step_tx.clone(), g2_rx));
    let img_new = cache.request([0xF3; 32], make_hook(3, started.clone(), step_tx, g3_rx));

    // Releasing exactly one blocked worker drains jobs strictly one at a time in priority order.
    let one = blockers.releases.pop().expect("at least one worker");
    one.send(()).ok();
    assert_eq!(step_rx.recv_timeout(Duration::from_secs(5)), Ok(3), "newest job 3 must start first (LIFO)");

    // Drawing/requesting img_old again via `pixels()` bumps its draw epoch ahead of img_mid.
    let _ = img_old.pixels();
    g3_tx.send(()).ok();
    assert_eq!(step_rx.recv_timeout(Duration::from_secs(5)), Ok(1), "re-requested job 1 must jump ahead of job 2");

    g1_tx.send(()).ok();
    assert_eq!(step_rx.recv_timeout(Duration::from_secs(5)), Ok(2), "remaining job 2 runs last");
    g2_tx.send(()).ok();

    blockers.release();
    assert_eq!(img_old.wait(), Ok([1, 1]));
    assert_eq!(img_mid.wait(), Ok([1, 1]));
    assert_eq!(img_new.wait(), Ok([1, 1]));
    assert_eq!(*started.lock().unwrap(), vec![3, 1, 2]);
}

#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "jpeg", feature = "webp"))]
#[test]
fn jpeg_and_webp_decoders_abort_cleanly_when_alive_is_false() {
    use crate::mips::ResizeTarget;
    use image::ImageEncoder;

    let rgb = [110u8, 150, 200].repeat(128 * 128);
    let mut jpg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpg, 85)
        .write_image(&rgb, 128, 128, image::ExtendedColorType::Rgb8)
        .unwrap();
    let mut webp = Vec::new();
    image::codecs::webp::WebPEncoder::new_lossless(&mut webp)
        .write_image(&rgb, 128, 128, image::ExtendedColorType::Rgb8)
        .unwrap();

    // Flip alive false right after the first check so decode aborts mid-pipeline without returning Ok/Err.
    let jpg_checks = AtomicUsize::new(0);
    let jpg_res = crate::decode::decode_still_raster_alive(
        &jpg,
        ImageLimits::new(),
        Some(ResizeTarget::max_square(64)),
        &|| jpg_checks.fetch_add(1, Ordering::SeqCst) < 2,
    );
    assert!(jpg_res.is_none(), "JPEG decode must return None on cancellation");

    let webp_checks = AtomicUsize::new(0);
    let webp_res = crate::decode::decode_still_raster_alive(
        &webp,
        ImageLimits::new(),
        Some(ResizeTarget::max_square(64)),
        &|| webp_checks.fetch_add(1, Ordering::SeqCst) < 2,
    );
    assert!(webp_res.is_none(), "WebP decode must return None on cancellation");
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn reentrant_wait_inside_waker_and_pixel_subscriber_does_not_deadlock() {
    let slot: Arc<Mutex<Option<Image>>> = Arc::new(Mutex::new(None));
    let waker_res: Arc<Mutex<Option<Result<[u32; 2], String>>>> = Arc::new(Mutex::new(None));
    let waker_done = Arc::new(AtomicBool::new(false));
    let (slot_w, res_w, done_w) = (Arc::clone(&slot), Arc::clone(&waker_res), Arc::clone(&waker_done));
    let cache = ImageCache::new(Arc::new(move || {
        let img = slot_w.lock().unwrap().clone().expect("image stored before gate release");
        *res_w.lock().unwrap() = Some(img.wait().map_err(|e| e.to_string()));
        done_w.store(true, Ordering::Release);
    }));

    let (release, gate) = mpsc::channel();
    let img = cache.request(
        [0xE9; 32],
        Input::Gated(Box::new(Input::Rgba(2, 2, vec![255; 2 * 2 * 4].into())), gate),
    );
    *slot.lock().unwrap() = Some(img.clone());

    let sub_res: Arc<Mutex<Option<Result<[u32; 2], String>>>> = Arc::new(Mutex::new(None));
    let (img_sub, res_sub) = (img.clone(), Arc::clone(&sub_res));
    let sub_wake = rune_core::live::Wake::new(Arc::new(move || {
        *res_sub.lock().unwrap() = Some(img_sub.wait().map_err(|e| e.to_string()));
    }));
    let _sub = img.pixels().source.subscribe(&sub_wake);

    // An external thread waiting on the same image must still wait until the cache waker finishes.
    let (ext_tx, ext_rx) = mpsc::channel();
    let (img_ext, done_ext) = (img.clone(), Arc::clone(&waker_done));
    let ext = std::thread::spawn(move || {
        let got = img_ext.wait().map_err(|e| e.to_string());
        ext_tx.send((got, done_ext.load(Ordering::Acquire))).ok();
    });

    release.send(()).unwrap();
    let (ext_got, saw_waker_done) = ext_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("external Image::wait() must complete without deadlocking");
    ext.join().unwrap();

    assert_eq!(ext_got, Ok([2, 2]));
    assert!(saw_waker_done, "external Image::wait() must not unblock before the cache waker finishes");
    assert_eq!(*waker_res.lock().unwrap(), Some(Ok([2, 2])));
    assert_eq!(*sub_res.lock().unwrap(), Some(Ok([2, 2])));
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn panicking_pixel_subscriber_still_wakes_external_wait_callers() {
    let image = Image::new(Arc::new(State::new([0xEA; 32], Pixels::new())));
    let panic_wake = rune_core::live::Wake::new(Arc::new(|| {
        panic!("simulated pixel subscriber panic");
    }));
    let _sub = image.pixels().source.subscribe(&panic_wake);

    let (started_tx, started_rx) = mpsc::channel();
    let (wait_tx, wait_rx) = mpsc::channel();
    let img_wait = image.clone();
    let waiter = std::thread::spawn(move || {
        started_tx.send(()).ok();
        wait_tx.send(img_wait.wait().map_err(|e| e.to_string())).ok();
    });
    started_rx.recv_timeout(Duration::from_secs(5)).unwrap();

    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        image.finish(mip_chain(2, 1, &[200, 30, 30, 255, 200, 30, 30, 255]));
    }));
    assert!(res.is_err(), "panicking pixel subscriber must unwind out of finish");

    let got = wait_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("external Image::wait() must not strand when a pixel subscriber panics");
    waiter.join().unwrap();
    assert_eq!(got, Ok([2, 1]));
    assert_eq!(image.wait(), Ok([2, 1]));
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn canonical_follower_reentrant_wait_and_panicking_subscriber_never_deadlock_or_strand() {
    let canonical = Image::new(Arc::new(State::new([0xEB; 32], Pixels::new())));
    canonical.finish(mip_chain(4, 2, &[10, 20, 30, 255].repeat(4 * 2)));

    // 1. Ready follower: pixel subscriber and waker both call follower.wait() re-entrantly while
    //    an external waiter waits until the waker finishes; pixel subscriber fires once after ready.
    let follower = Image::new(Arc::new(State::new([0xEC; 32], Pixels::new())));
    let sub_calls = Arc::new(AtomicUsize::new(0));
    let sub_seen: Arc<Mutex<Option<(bool, Result<[u32; 2], String>)>>> = Arc::new(Mutex::new(None));
    let (f_sub, calls_s, seen_s) = (follower.clone(), Arc::clone(&sub_calls), Arc::clone(&sub_seen));
    let sub_wake = rune_core::live::Wake::new(Arc::new(move || {
        calls_s.fetch_add(1, Ordering::Relaxed);
        *seen_s.lock().unwrap() = Some((f_sub.is_ready(), f_sub.wait().map_err(|e| e.to_string())));
    }));
    let _sub = follower.pixels().source.subscribe(&sub_wake);

    let waker_res: Arc<Mutex<Option<Result<[u32; 2], String>>>> = Arc::new(Mutex::new(None));
    let waker_done = Arc::new(AtomicBool::new(false));
    let (f_w, res_w, done_w) = (follower.clone(), Arc::clone(&waker_res), Arc::clone(&waker_done));
    let waker: rune_core::Waker = Arc::new(move || {
        *res_w.lock().unwrap() = Some(f_w.wait().map_err(|e| e.to_string()));
        done_w.store(true, Ordering::Release);
    });

    let (started_tx, started_rx) = mpsc::channel();
    let (ext_tx, ext_rx) = mpsc::channel();
    let (f_ext, done_ext) = (follower.clone(), Arc::clone(&waker_done));
    let ext = std::thread::spawn(move || {
        started_tx.send(()).ok();
        let got = f_ext.wait().map_err(|e| e.to_string());
        ext_tx.send((got, done_ext.load(Ordering::Acquire))).ok();
    });
    started_rx.recv_timeout(Duration::from_secs(5)).unwrap();

    follower.finish_from_canonical(canonical.state(), Some(&waker));
    let (ext_got, saw_waker_done) = ext_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("external follower wait must not deadlock");
    ext.join().unwrap();
    assert_eq!(ext_got, Ok([4, 2]));
    assert!(saw_waker_done, "external follower wait must wait for follower waker");
    assert_eq!(sub_calls.load(Ordering::Relaxed), 1, "follower pixel subscriber must fire once");
    assert_eq!(*sub_seen.lock().unwrap(), Some((true, Ok([4, 2]))));
    assert_eq!(*waker_res.lock().unwrap(), Some(Ok([4, 2])));

    // 2. Ready follower with a panicking pixel subscriber still wakes external waiters.
    let follower_panic = Image::new(Arc::new(State::new([0xED; 32], Pixels::new())));
    let panic_wake = rune_core::live::Wake::new(Arc::new(|| panic!("follower subscriber panic")));
    let _sub_p = follower_panic.pixels().source.subscribe(&panic_wake);

    let (p_start_tx, p_start_rx) = mpsc::channel();
    let (p_wait_tx, p_wait_rx) = mpsc::channel();
    let f_p = follower_panic.clone();
    let waiter_p = std::thread::spawn(move || {
        p_start_tx.send(()).ok();
        p_wait_tx.send(f_p.wait().map_err(|e| e.to_string())).ok();
    });
    p_start_rx.recv_timeout(Duration::from_secs(5)).unwrap();

    let unwind = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        follower_panic.finish_from_canonical(canonical.state(), None);
    }));
    assert!(unwind.is_err());
    assert_eq!(p_wait_rx.recv_timeout(Duration::from_secs(5)), Ok(Ok([4, 2])));
    waiter_p.join().unwrap();
    assert_eq!(follower_panic.wait(), Ok([4, 2]));

    // 3. Deferred follower: re-entrant wait + panicking subscriber neither deadlocks nor strands.
    let follower_def = Image::new(Arc::new(State::new([0xEE; 32], Pixels::new())));
    let def_reentrant: Arc<Mutex<Option<Result<[u32; 2], String>>>> = Arc::new(Mutex::new(None));
    let (f_def_sub, def_res) = (follower_def.clone(), Arc::clone(&def_reentrant));
    let def_wake = rune_core::live::Wake::new(Arc::new(move || {
        *def_res.lock().unwrap() = Some(f_def_sub.wait().map_err(|e| e.to_string()));
        panic!("deferred follower subscriber panic");
    }));
    let _sub_d = follower_def.pixels().source.subscribe(&def_wake);

    let (d_start_tx, d_start_rx) = mpsc::channel();
    let (d_wait_tx, d_wait_rx) = mpsc::channel();
    let f_d = follower_def.clone();
    let waiter_d = std::thread::spawn(move || {
        d_start_tx.send(()).ok();
        d_wait_tx.send(f_d.wait().map_err(|e| e.to_string())).ok();
    });
    d_start_rx.recv_timeout(Duration::from_secs(5)).unwrap();

    let def_unwind = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = follower_def.populate_decoded_from_canonical(canonical.state(), true);
    }));
    assert!(def_unwind.is_err());
    assert_eq!(*def_reentrant.lock().unwrap(), Some(Ok([4, 2])));
    assert_eq!(d_wait_rx.recv_timeout(Duration::from_secs(5)), Ok(Ok([4, 2])));
    waiter_d.join().unwrap();
    assert!(!follower_def.is_ready());
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn two_followers_isolate_panicking_subscriber_and_wake_sibling_and_primary() {
    let spawn_waiter = |img: Image| {
        let (start_tx, start_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let handle = std::thread::spawn(move || {
            start_tx.send(()).ok();
            done_tx.send(img.wait().map_err(|e| e.to_string())).ok();
        });
        start_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        (handle, done_rx)
    };

    // 1. Ready drain_followers: follower #1's pixel subscriber panics; follower #2 and primary still complete.
    let canonical = Image::new(Arc::new(State::new([0xEF; 32], Pixels::new())));
    let follower_1 = Image::new(Arc::new(State::new([0xF0; 32], Pixels::new())));
    let follower_2 = Image::new(Arc::new(State::new([0xF1; 32], Pixels::new())));

    let f1_panic = rune_core::live::Wake::new(Arc::new(|| panic!("follower #1 subscriber panic")));
    let _sub_f1 = follower_1.pixels().source.subscribe(&f1_panic);

    let f2_waker_fired = Arc::new(AtomicBool::new(false));
    let f2_flag = Arc::clone(&f2_waker_fired);
    let f2_waker: rune_core::Waker = Arc::new(move || {
        f2_flag.store(true, Ordering::Release);
    });
    if let crate::Followers::Decoding(list) = &mut *canonical.state().followers.lock().unwrap() {
        list.push((Arc::downgrade(follower_1.state()), Arc::new(|| {})));
        list.push((Arc::downgrade(follower_2.state()), f2_waker));
    } else {
        panic!("expected Followers::Decoding");
    }

    let (h_can, rx_can) = spawn_waiter(canonical.clone());
    let (h_f1, rx_f1) = spawn_waiter(follower_1.clone());
    let (h_f2, rx_f2) = spawn_waiter(follower_2.clone());

    let unwind = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        canonical.finish(mip_chain(4, 2, &[10, 20, 30, 255].repeat(4 * 2)));
    }));
    assert!(unwind.is_err(), "first follower panic must propagate via resume_unwind");

    assert_eq!(rx_can.recv_timeout(Duration::from_secs(5)), Ok(Ok([4, 2])));
    assert_eq!(rx_f1.recv_timeout(Duration::from_secs(5)), Ok(Ok([4, 2])));
    assert_eq!(rx_f2.recv_timeout(Duration::from_secs(5)), Ok(Ok([4, 2])));
    h_can.join().unwrap();
    h_f1.join().unwrap();
    h_f2.join().unwrap();
    assert!(follower_2.is_ready(), "sibling follower #2 must finish ready despite follower #1 panic");
    assert!(f2_waker_fired.load(Ordering::Acquire), "sibling follower #2 waker must fire");

    // 2. Deferred notify_followers_decoded: deferred follower #1 panics; deferred follower #2 still wakes.
    let def_can = Image::new(Arc::new(State::new([0xF2; 32], Pixels::new())));
    let def_f1 = Image::new(Arc::new(State::new([0xF3; 32], Pixels::new())));
    let def_f2 = Image::new(Arc::new(State::new([0xF4; 32], Pixels::new())));

    let def_f1_panic = rune_core::live::Wake::new(Arc::new(|| panic!("deferred follower #1 panic")));
    let _sub_df1 = def_f1.pixels().source.subscribe(&def_f1_panic);

    if let crate::Followers::Decoding(list) = &mut *def_can.state().followers.lock().unwrap() {
        list.push((Arc::downgrade(def_f1.state()), Arc::new(|| {})));
        list.push((Arc::downgrade(def_f2.state()), Arc::new(|| {})));
    } else {
        panic!("expected Followers::Decoding");
    }
    assert!(
        def_can
            .state()
            .decoded
            .set(Ok(crate::DecodedSlot::Retained(Arc::new(
                mip_chain(4, 2, &[10, 20, 30, 255].repeat(4 * 2)).unwrap(),
            ))))
            .is_ok()
    );

    let (h_df1, rx_df1) = spawn_waiter(def_f1.clone());
    let (h_df2, rx_df2) = spawn_waiter(def_f2.clone());

    let def_unwind = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        def_can.notify_followers_decoded();
    }));
    assert!(def_unwind.is_err(), "deferred follower #1 panic must propagate after sibling completes");
    assert_eq!(rx_df1.recv_timeout(Duration::from_secs(5)), Ok(Ok([4, 2])));
    assert_eq!(rx_df2.recv_timeout(Duration::from_secs(5)), Ok(Ok([4, 2])));
    h_df1.join().unwrap();
    h_df2.join().unwrap();
    assert!(!def_f2.is_ready());
}
