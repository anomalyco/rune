use super::*;
use crate::video::Player;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, mpsc};

#[test]
fn audio_registry_prunes_dead_weaks_on_push_and_keeps_live_clips() {
    let mut dropped = Vec::new();
    for _ in 0..64 {
        let clip = Player::audio("missing.m4a");
        dropped.push(Arc::downgrade(&clip.shared));
        drop(clip);
    }
    assert!(dropped.iter().all(|w| w.strong_count() == 0), "all dropped clips must be dead");

    let live = Player::audio("missing.m4a");
    let live_weak = Arc::downgrade(&live.shared);

    let audio = AUDIO.lock().unwrap_or_else(|e| e.into_inner());
    assert!(audio.iter().any(|w| Weak::ptr_eq(w, &live_weak)), "live audio clip stays registered");
    let leaked = dropped.iter().filter(|dead| audio.iter().any(|w| Weak::ptr_eq(w, dead))).count();
    assert_eq!(leaked, 0, "dead Weak entries must be pruned on push");
    drop(audio);
    drop(live);
}

#[test]
fn poster_pool_preserves_fifo_order_with_single_worker() {
    struct Job {
        id: usize,
        gate: Option<Arc<(Mutex<bool>, Condvar)>>,
        started: Option<mpsc::Sender<()>>,
        log: Arc<Mutex<Vec<usize>>>,
        done: Arc<(Mutex<usize>, Condvar)>,
    }

    static POOL: PosterPool<Job> = PosterPool::new(1);

    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let (started_tx, started_rx) = mpsc::channel();
    let log = Arc::new(Mutex::new(Vec::new()));
    let done = Arc::new((Mutex::new(0usize), Condvar::new()));
    let handles: Arc<Mutex<Vec<std::thread::JoinHandle<()>>>> = Arc::new(Mutex::new(Vec::new()));

    fn run(job: Job) {
        if let Some(tx) = job.started {
            tx.send(()).ok();
        }
        if let Some(gate) = job.gate {
            let (lock, cv) = &*gate;
            let _g = cv.wait_while(lock.lock().unwrap(), |open| !*open).unwrap();
        }
        job.log.lock().unwrap().push(job.id);
        let (lock, cv) = &*job.done;
        *lock.lock().unwrap() += 1;
        cv.notify_all();
    }

    fn fail(_: Job) {
        panic!("spawn succeeds in FIFO test");
    }

    for id in 0..5 {
        let handles_ref = handles.clone();
        POOL.enqueue(
            Job {
                id,
                gate: (id == 0).then(|| gate.clone()),
                started: (id == 0).then(|| started_tx.clone()),
                log: log.clone(),
                done: done.clone(),
            },
            |_| true,
            |work| {
                let h = std::thread::Builder::new().name("poster-fifo-test".into()).spawn(work)?;
                handles_ref.lock().unwrap().push(h);
                Ok(())
            },
            run,
            fail,
        );
        if id == 0 {
            started_rx.recv_timeout(Duration::from_secs(5)).expect("worker started job 0");
        }
    }

    {
        let (lock, cv) = &*gate;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    }
    {
        let (lock, cv) = &*done;
        let guard = cv.wait_while(lock.lock().unwrap(), |n| *n < 5).unwrap();
        assert_eq!(*guard, 5);
    }
    for h in handles.lock().unwrap().drain(..) {
        h.join().unwrap();
    }
    assert_eq!(*log.lock().unwrap(), vec![0, 1, 2, 3, 4], "queued jobs run in FIFO order");
    assert_eq!(POOL.state.lock().unwrap().workers, 0, "worker exits once queue drains");
}

#[test]
fn poster_pool_bounds_concurrent_workers_and_exits_when_drained() {
    struct Job {
        active: Arc<AtomicUsize>,
        peak: Arc<AtomicUsize>,
        entered: Arc<(Mutex<usize>, Condvar)>,
        release: Arc<(Mutex<bool>, Condvar)>,
        completed: Arc<(Mutex<usize>, Condvar)>,
    }

    static POOL: PosterPool<Job> = PosterPool::new(2);

    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let entered = Arc::new((Mutex::new(0usize), Condvar::new()));
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let completed = Arc::new((Mutex::new(0usize), Condvar::new()));
    let handles: Arc<Mutex<Vec<std::thread::JoinHandle<()>>>> = Arc::new(Mutex::new(Vec::new()));
    let spawned_count = Arc::new(AtomicUsize::new(0));

    fn run(job: Job) {
        let now = job.active.fetch_add(1, Ordering::SeqCst) + 1;
        job.peak.fetch_max(now, Ordering::SeqCst);
        {
            let (lock, cv) = &*job.entered;
            *lock.lock().unwrap() += 1;
            cv.notify_all();
        }
        {
            let (lock, cv) = &*job.release;
            let _g = cv.wait_while(lock.lock().unwrap(), |open| !*open).unwrap();
        }
        job.active.fetch_sub(1, Ordering::SeqCst);
        let (lock, cv) = &*job.completed;
        *lock.lock().unwrap() += 1;
        cv.notify_all();
    }

    fn fail(_: Job) {
        panic!("spawn succeeds in bound test");
    }

    let total = 10;
    for _ in 0..total {
        let handles_ref = handles.clone();
        let spawned_ref = spawned_count.clone();
        POOL.enqueue(
            Job {
                active: active.clone(),
                peak: peak.clone(),
                entered: entered.clone(),
                release: release.clone(),
                completed: completed.clone(),
            },
            |_| true,
            |work| {
                spawned_ref.fetch_add(1, Ordering::SeqCst);
                let h = std::thread::Builder::new().name("poster-bound-test".into()).spawn(work)?;
                handles_ref.lock().unwrap().push(h);
                Ok(())
            },
            run,
            fail,
        );
    }

    let expected_cap = 2usize.min(std::thread::available_parallelism().map_or(1, |n| n.get())).max(1);
    {
        let (lock, cv) = &*entered;
        let _g = cv.wait_while(lock.lock().unwrap(), |n| *n < expected_cap).unwrap();
    }
    assert!(peak.load(Ordering::SeqCst) <= 2, "concurrent workers must stay <= 2");
    assert!(spawned_count.load(Ordering::SeqCst) <= 2, "must spawn at most 2 OS threads for {total} jobs");

    {
        let (lock, cv) = &*release;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    }
    {
        let (lock, cv) = &*completed;
        let guard = cv.wait_while(lock.lock().unwrap(), |n| *n < total).unwrap();
        assert_eq!(*guard, total);
    }
    for h in handles.lock().unwrap().drain(..) {
        h.join().unwrap();
    }
    assert_eq!(POOL.state.lock().unwrap().workers, 0, "all workers exit after queue drains");
}

#[test]
fn poster_pool_prunes_dead_jobs_before_running() {
    struct Job {
        id: usize,
        live: Arc<AtomicBool>,
        gate: Option<Arc<(Mutex<bool>, Condvar)>>,
        started: Option<mpsc::Sender<()>>,
        ran: Arc<Mutex<Vec<usize>>>,
        done: Arc<(Mutex<usize>, Condvar)>,
    }

    static POOL: PosterPool<Job> = PosterPool::new(1);

    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let (started_tx, started_rx) = mpsc::channel();
    let ran = Arc::new(Mutex::new(Vec::new()));
    let done = Arc::new((Mutex::new(0usize), Condvar::new()));
    let handles: Arc<Mutex<Vec<std::thread::JoinHandle<()>>>> = Arc::new(Mutex::new(Vec::new()));

    fn run(job: Job) {
        if let Some(tx) = job.started {
            tx.send(()).ok();
        }
        if let Some(gate) = job.gate {
            let (lock, cv) = &*gate;
            let _g = cv.wait_while(lock.lock().unwrap(), |open| !*open).unwrap();
        }
        job.ran.lock().unwrap().push(job.id);
        let (lock, cv) = &*job.done;
        *lock.lock().unwrap() += 1;
        cv.notify_all();
    }

    fn fail(_: Job) {
        panic!("spawn succeeds in prune test");
    }

    let spawn = |handles_ref: Arc<Mutex<Vec<std::thread::JoinHandle<()>>>>| {
        move |work: Box<dyn FnOnce() + Send>| {
            let h = std::thread::Builder::new().name("poster-prune-test".into()).spawn(work)?;
            handles_ref.lock().unwrap().push(h);
            Ok(())
        }
    };

    let live0 = Arc::new(AtomicBool::new(true));
    let dead1 = Arc::new(AtomicBool::new(true));
    let live2 = Arc::new(AtomicBool::new(true));

    POOL.enqueue(
        Job { id: 0, live: live0, gate: Some(gate.clone()), started: Some(started_tx), ran: ran.clone(), done: done.clone() },
        |j| j.live.load(Ordering::Acquire),
        spawn(handles.clone()),
        run,
        fail,
    );
    started_rx.recv_timeout(Duration::from_secs(5)).expect("worker started job 0");

    // Enqueue job 1 while worker is busy, then mark job 1 dead before enqueueing job 2.
    POOL.enqueue(
        Job { id: 1, live: dead1.clone(), gate: None, started: None, ran: ran.clone(), done: done.clone() },
        |j| j.live.load(Ordering::Acquire),
        spawn(handles.clone()),
        run,
        fail,
    );
    dead1.store(false, Ordering::Release);
    POOL.enqueue(
        Job { id: 2, live: live2, gate: None, started: None, ran: ran.clone(), done: done.clone() },
        |j| j.live.load(Ordering::Acquire),
        spawn(handles.clone()),
        run,
        fail,
    );

    {
        let (lock, cv) = &*gate;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    }
    {
        let (lock, cv) = &*done;
        let guard = cv.wait_while(lock.lock().unwrap(), |n| *n < 2).unwrap();
        assert_eq!(*guard, 2);
    }
    for h in handles.lock().unwrap().drain(..) {
        h.join().unwrap();
    }
    assert_eq!(*ran.lock().unwrap(), vec![0, 2], "dead queued job must be pruned without running");
}

#[test]
fn poster_pool_handles_spawn_failure_without_panicking() {
    struct Job {
        id: usize,
        gate: Option<Arc<(Mutex<bool>, Condvar)>>,
        started: Option<mpsc::Sender<()>>,
        ran: Arc<Mutex<Vec<usize>>>,
        failed: Arc<Mutex<Vec<usize>>>,
        done: Arc<(Mutex<usize>, Condvar)>,
    }

    static ZERO_WORKERS_POOL: PosterPool<Job> = PosterPool::new(2);
    static LIVE_WORKER_POOL: PosterPool<Job> = PosterPool::new(2);

    fn run(job: Job) {
        if let Some(tx) = job.started {
            tx.send(()).ok();
        }
        if let Some(gate) = job.gate {
            let (lock, cv) = &*gate;
            let _g = cv.wait_while(lock.lock().unwrap(), |open| !*open).unwrap();
        }
        job.ran.lock().unwrap().push(job.id);
        let (lock, cv) = &*job.done;
        *lock.lock().unwrap() += 1;
        cv.notify_all();
    }

    fn fail(job: Job) {
        job.failed.lock().unwrap().push(job.id);
    }

    // 1. Spawn fails when no workers are alive: settles job via `fail` without panicking.
    let ran = Arc::new(Mutex::new(Vec::new()));
    let failed = Arc::new(Mutex::new(Vec::new()));
    let done = Arc::new((Mutex::new(0usize), Condvar::new()));
    ZERO_WORKERS_POOL.enqueue(
        Job { id: 7, gate: None, started: None, ran: ran.clone(), failed: failed.clone(), done: done.clone() },
        |_| true,
        |_| Err(std::io::Error::new(std::io::ErrorKind::WouldBlock, "EAGAIN")),
        run,
        fail,
    );
    assert_eq!(*failed.lock().unwrap(), vec![7]);
    assert!(ran.lock().unwrap().is_empty());
    assert_eq!(ZERO_WORKERS_POOL.state.lock().unwrap().workers, 0);
    assert!(ZERO_WORKERS_POOL.state.lock().unwrap().jobs.is_empty());

    // 2. Spawn fails for a second worker while one worker is already running: job stays queued
    // and is drained by the surviving worker rather than failing.
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let (started_tx, started_rx) = mpsc::channel();
    let ran2 = Arc::new(Mutex::new(Vec::new()));
    let failed2 = Arc::new(Mutex::new(Vec::new()));
    let done2 = Arc::new((Mutex::new(0usize), Condvar::new()));
    let handles: Arc<Mutex<Vec<std::thread::JoinHandle<()>>>> = Arc::new(Mutex::new(Vec::new()));

    let handles_ref = handles.clone();
    LIVE_WORKER_POOL.enqueue(
        Job { id: 1, gate: Some(gate.clone()), started: Some(started_tx), ran: ran2.clone(), failed: failed2.clone(), done: done2.clone() },
        |_| true,
        |work| {
            let h = std::thread::Builder::new().name("poster-survive-test".into()).spawn(work)?;
            handles_ref.lock().unwrap().push(h);
            Ok(())
        },
        run,
        fail,
    );
    started_rx.recv_timeout(Duration::from_secs(5)).expect("worker 1 started");

    LIVE_WORKER_POOL.enqueue(
        Job { id: 2, gate: None, started: None, ran: ran2.clone(), failed: failed2.clone(), done: done2.clone() },
        |_| true,
        |_| Err(std::io::Error::new(std::io::ErrorKind::WouldBlock, "EAGAIN")),
        run,
        fail,
    );
    assert!(failed2.lock().unwrap().is_empty(), "surviving worker must drain queued job");

    {
        let (lock, cv) = &*gate;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    }
    {
        let (lock, cv) = &*done2;
        let guard = cv.wait_while(lock.lock().unwrap(), |n| *n < 2).unwrap();
        assert_eq!(*guard, 2);
    }
    for h in handles.lock().unwrap().drain(..) {
        h.join().unwrap();
    }
    assert_eq!(*ran2.lock().unwrap(), vec![1, 2]);
    assert!(failed2.lock().unwrap().is_empty());
    assert_eq!(LIVE_WORKER_POOL.state.lock().unwrap().workers, 0);
}

#[test]
fn fail_poster_job_resets_busy_records_error_and_wakes_windows() {
    let v = Player::file("missing.mp4");
    let woke = Arc::new(AtomicUsize::new(0));
    let woke_ref = woke.clone();
    let wake = rune_core::live::Wake::new(Arc::new(move || {
        woke_ref.fetch_add(1, Ordering::SeqCst);
    }));
    v.shared.wakes.lock().unwrap().push(Arc::downgrade(&wake));

    let (posters, decoded) = {
        let native = v.shared.native.lock().unwrap();
        let mut slot = native.posters.lock().unwrap();
        slot.want = Some((0.5, Attempt(3)));
        slot.busy = true;
        (native.posters.clone(), native.decoded.clone())
    };
    fail_poster_job(PosterJob {
        posters: posters.clone(),
        clip: Arc::downgrade(&v.shared),
        source: v.shared.source.clone(),
        headers: v.shared.headers.clone(),
        kind: v.shared.kind,
        decoded,
    });

    let slot = posters.lock().unwrap();
    assert!(!slot.busy, "busy must reset on spawn failure so future requests can retry");
    assert!(slot.want.is_none());
    let (attempt, result) = slot.done.as_ref().expect("spawn failure must record done error");
    assert_eq!(*attempt, Attempt(3));
    assert!(result.is_err());
    assert_eq!(woke.load(Ordering::SeqCst), 1, "window wake must fire after releasing locks");
}

#[allow(unsafe_code)]
fn with_solid_cgimage<R>(
    space_name: rune_objc::cf::CFStringRef,
    rgba: [u8; 4],
    f: impl FnOnce(&rune_objc::core_graphics::CGImage) -> R,
) -> R {
    use rune_objc::core_graphics::{
        CGColorSpace, CGContext, CGImageAlphaInfo, CGImageByteOrderInfo,
    };
    let (w, h) = (2usize, 2usize);
    let mut buf = rgba.repeat(w * h);
    // SAFETY: caller passes an immutable static CoreGraphics color space name `CFStringRef`.
    let space = unsafe { CGColorSpace::with_name(space_name) }.expect("valid CGColorSpace");
    let info = CGImageAlphaInfo::PremultipliedLast.0 | CGImageByteOrderInfo::Order32Big.0;
    // SAFETY: `buf` has length `w * h * 4` matching 8-bpc 32-bpp `info` with stride `w * 4`,
    // and outlives both `ctx` and `img`.
    let ctx = unsafe { CGContext::new_bitmap(buf.as_mut_ptr().cast(), w, h, 8, w * 4, Some(&space), info) }
        .expect("CGBitmapContextCreate");
    let img = ctx.create_image().expect("CGBitmapContextCreateImage");
    let out = f(&img);
    drop(img);
    drop(ctx);
    drop(buf);
    out
}

#[allow(unsafe_code)]
#[test]
fn cgimage_wide_gamut_preserves_display_p3_in_rgba_and_bgra() {
    use rune_objc::core_graphics::{
        kCGColorSpaceDisplayP3, kCGColorSpaceITUR_709, kCGColorSpaceITUR_2020, kCGColorSpaceSRGB,
    };
    use rune_image::ColorGamut;

    // Out-of-sRGB-gamut Display P3 red-orange: sRGB conversion would clip this to [255, 0, 0, 255].
    let sample = [235u8, 30, 20, 255];

    // SAFETY: `kCGColorSpace*` are immutable static CoreGraphics color space name constants.
    let (p3_name, srgb_name, rec709_name, rec2020_name) = unsafe {
        (kCGColorSpaceDisplayP3, kCGColorSpaceSRGB, kCGColorSpaceITUR_709, kCGColorSpaceITUR_2020)
    };

    with_solid_cgimage(p3_name, sample, |img| {
        let (w, h, rgba, gamut) = asset::rgba(img).unwrap();
        assert_eq!((w, h, gamut), (2, 2, ColorGamut::DisplayP3));
        for c in 0..4 {
            assert!(rgba[c].abs_diff(sample[c]) <= 1, "P3 rgba ch {c}: got {:?}, want {sample:?}", &rgba[..4]);
        }
        let bf = asset::bgra(img).unwrap();
        assert_eq!((bf.width, bf.height, bf.color.gamut), (2, 2, ColorGamut::DisplayP3));
        assert_eq!(bf.color.transfer, crate::native_surface::Transfer::Srgb);
        let want_bgra = [sample[2], sample[1], sample[0], 255];
        for c in 0..4 {
            assert!(bf.planes[0][c].abs_diff(want_bgra[c]) <= 1, "P3 bgra ch {c}: got {:?}", &bf.planes[0][..4]);
        }
    });

    with_solid_cgimage(srgb_name, sample, |img| {
        let (_, _, rgba, gamut) = asset::rgba(img).unwrap();
        assert_eq!(gamut, ColorGamut::Srgb);
        assert_eq!(&rgba[..4], &sample);
        let bf = asset::bgra(img).unwrap();
        assert_eq!(bf.color.gamut, ColorGamut::Srgb);
        assert_eq!(&bf.planes[0][..4], &[sample[2], sample[1], sample[0], 255]);
    });

    with_solid_cgimage(rec709_name, sample, |img| {
        assert_eq!(asset::rgba(img).unwrap().3, ColorGamut::Srgb);
        assert_eq!(asset::bgra(img).unwrap().color.gamut, ColorGamut::Srgb);
    });

    with_solid_cgimage(rec2020_name, sample, |img| {
        assert_eq!(asset::rgba(img).unwrap().3, ColorGamut::DisplayP3);
        assert_eq!(asset::bgra(img).unwrap().color.gamut, ColorGamut::DisplayP3);
    });
}
/// Paused videos in `Stage::Loading` with a queued resume seek (from `Event::PlayerMade`),
/// paused videos with an in-flight seek started while playing, and stale paused seeks past
/// `SEEK_PATIENCE` are all evictable without stranding live `AVPlayer` instances, while a fresh
/// user-initiated paused seek stays protected. Drawing a different paused video drains other
/// paused video players without removing the caller itself from `PARKED`.
#[test]
fn evictable_and_keeping_self_cover_resume_seeks_and_scroll_dwell() {
    use crate::video::phases::{Event, Item, SEEK_PATIENCE, step};
    use crate::video::{Meta, Pending, Seek};

    let _only = crate::video::tests::PARKED_TESTS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let now = rune_core::time::now();
    let sample_meta = Meta { duration: 1.0, size: Some((64, 36)), frame: Some(0.25), sound: false };
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rune/tests/fixtures/rgbw.mp4");

    // 1. Paused while Stage::Loading with a pending resume seek queued by Event::PlayerMade.
    let loading_resume = Player::file(&path);
    {
        let mut c = loading_resume.shared.ctl.lock().unwrap();
        c.open(Ok(sample_meta));
        c.time = 0.6;
        step(&mut c, Event::PlayerMade { created: now });
        assert_eq!(c.pending, Some(Pending::Seek(Seek::exact(0.6))));
        assert!(evictable_with(&c, false, super::pip_state::PipPhase::Detached, now), "loading-paused video with resume seek must be evictable");
        assert!(!evictable_with(&c, false, super::pip_state::PipPhase::Active { possible: true }, now), "PiP-pinned video must never be evictable");
    }

    // 2. Ready paused with an in-flight Settle::Seeking: evictable when started from play or expired.
    let ready_seeking = Player::file(&path);
    {
        let mut c = ready_seeking.shared.ctl.lock().unwrap();
        c.open(Ok(sample_meta));
        step(&mut c, Event::PlayerMade { created: now });
        step(&mut c, Event::Item { item: Item::Ready, now });
        step(&mut c, Event::Seek { to: 0.5, exact: true });
        step(&mut c, Event::Reconcile { now });
        assert!(c.pending.is_none());
        assert!(c.is_seeking());
        assert!(!evictable_with(&c, false, super::pip_state::PipPhase::Detached, now), "fresh paused seek stays protected");
        assert!(evictable_with(&c, true, super::pip_state::PipPhase::Detached, now), "seek started while playing is evictable once paused");
        assert!(!evictable_with(&c, true, super::pip_state::PipPhase::Active { possible: true }, now), "PiP-pinned video stays protected even after play-seek pause");
        assert!(
            evictable_with(&c, false, super::pip_state::PipPhase::Detached, now + SEEK_PATIENCE + Duration::from_millis(1)),
            "abandoned off-screen paused seek becomes evictable past SEEK_PATIENCE"
        );
    }

    // 3. `take_other_parked_videos_keeping_self` drains off-screen paused clips while keeping
    // the paused caller itself registered in PARKED.
    let offscreen = Player::file(&path);
    {
        let mut c = offscreen.shared.ctl.lock().unwrap();
        c.open(Ok(sample_meta));
        step(&mut c, Event::PlayerMade { created: now });
        step(&mut c, Event::Item { item: Item::Ready, now });
        step(&mut c, Event::Framed { shown: 0.25 });
        c.time = 0.25;
    }
    let onscreen = Player::file(&path);
    {
        let mut c = onscreen.shared.ctl.lock().unwrap();
        c.open(Ok(sample_meta));
        step(&mut c, Event::PlayerMade { created: now });
        step(&mut c, Event::Item { item: Item::Ready, now });
        step(&mut c, Event::Framed { shown: 0.0 });
    }
    assert!(parked_with(&offscreen.shared).is_empty());
    assert!(parked_with(&loading_resume.shared).is_empty());
    assert!(parked_with(&onscreen.shared).is_empty());

    let released = take_other_parked_videos_keeping_self(&onscreen.shared);
    assert_eq!(released.len(), 2, "both offscreen ready-paused and loading-resume videos drain");
    assert!(released.iter().any(|r| Arc::ptr_eq(r, &offscreen.shared)));
    assert!(released.iter().any(|r| Arc::ptr_eq(r, &loading_resume.shared)));
    assert!(!released.iter().any(|r| Arc::ptr_eq(r, &onscreen.shared)));

    // Evicting `loading_resume` preserves its resume time and pending seek intact.
    step(&mut loading_resume.shared.ctl.lock().unwrap(), Event::Parked);
    assert!((loading_resume.time() - 0.6).abs() < 1e-6);
    assert_eq!(loading_resume.shared.ctl.lock().unwrap().pending, Some(Pending::Seek(Seek::exact(0.6))));

    // `onscreen` stayed in PARKED, so a third video drains it.
    let incoming = Player::file(&path);
    let released_onscreen = take_other_parked_videos(&incoming.shared);
    assert_eq!(released_onscreen.len(), 1);
    assert!(Arc::ptr_eq(&released_onscreen[0], &onscreen.shared));
}

#[test]
fn poster_job_keeps_stream_delegate_alive_past_metadata_reads() {
    use crate::video::{ByteStream, MediaStream};

    const LEAD_PAD: usize = 4 * 1024 * 1024;
    const TRAIL_PAD: usize = 1024 * 1024;

    fn shift_stco_offsets(buf: &mut [u8], delta: u32) -> usize {
        let mut shifted = 0;
        let mut off = 0;
        while off + 8 <= buf.len() {
            let size = u32::from_be_bytes(buf[off..off + 4].try_into().unwrap()) as usize;
            assert!(size >= 8 && off + size <= buf.len(), "valid MP4 box at {off}");
            let kind = &buf[off + 4..off + 8];
            if kind == b"stco" {
                let count = u32::from_be_bytes(buf[off + 12..off + 16].try_into().unwrap()) as usize;
                for i in 0..count {
                    let pos = off + 16 + i * 4;
                    let cur = u32::from_be_bytes(buf[pos..pos + 4].try_into().unwrap());
                    buf[pos..pos + 4].copy_from_slice(&(cur + delta).to_be_bytes());
                    shifted += 1;
                }
            } else if matches!(kind, b"moov" | b"trak" | b"mdia" | b"minf" | b"stbl") {
                shifted += shift_stco_offsets(&mut buf[off + 8..off + size], delta);
            }
            off += size;
        }
        shifted
    }

    struct PaddedMp4Stream {
        head: Vec<u8>,
        lead_free_header: [u8; 8],
        mdat: Vec<u8>,
        trail_free_header: [u8; 8],
        mdat_reads: AtomicUsize,
    }

    impl PaddedMp4Stream {
        fn total_len(&self) -> usize {
            self.head.len() + LEAD_PAD + self.mdat.len() + TRAIL_PAD
        }
    }

    impl ByteStream for PaddedMp4Stream {
        fn len(&self) -> u64 {
            self.total_len() as u64
        }

        fn mime(&self) -> &str {
            "video/mp4"
        }

        fn ext(&self) -> &str {
            "mp4"
        }

        fn read_at(&self, offset: u64, dst: &mut [u8]) -> std::io::Result<usize> {
            let total = self.total_len();
            let start = usize::try_from(offset).unwrap_or(usize::MAX).min(total);
            if start >= total || dst.is_empty() {
                return Ok(0);
            }
            let len = dst.len().min(total - start);
            let end = start + len;
            let mdat_start = self.head.len() + LEAD_PAD;
            let mdat_end = mdat_start + self.mdat.len();
            if end > mdat_start && start < mdat_end {
                self.mdat_reads.fetch_add(1, Ordering::SeqCst);
            }
            dst[..len].fill(0);
            let overlay = |out: &mut [u8], region_start: usize, src: &[u8]| {
                let ov_start = start.max(region_start);
                let ov_end = end.min(region_start + src.len());
                if ov_start < ov_end {
                    out[ov_start - start..ov_end - start]
                        .copy_from_slice(&src[ov_start - region_start..ov_end - region_start]);
                }
            };
            overlay(&mut dst[..len], 0, &self.head);
            overlay(&mut dst[..len], self.head.len(), &self.lead_free_header);
            overlay(&mut dst[..len], mdat_start, &self.mdat);
            overlay(&mut dst[..len], mdat_end, &self.trail_free_header);
            Ok(len)
        }
    }

    // Build a valid faststart MP4 whose `mdat` sits 4 MiB past `moov` (and 1 MiB before EOF),
    // so AVFoundation's metadata probe never prefetches the video samples and `asset::image`
    // requires the resource-loader delegate to stay alive after `asset::open` returns.
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rune/tests/fixtures/rgbw.mp4");
    let raw = std::fs::read(&path).expect("read rgbw.mp4");
    let mut mdat_offset = None;
    let mut off = 0;
    while off + 8 <= raw.len() {
        let size = u32::from_be_bytes(raw[off..off + 4].try_into().unwrap()) as usize;
        assert!(size >= 8 && off + size <= raw.len(), "valid top-level MP4 box at {off}");
        if &raw[off + 4..off + 8] == b"mdat" {
            mdat_offset = Some(off);
            break;
        }
        off += size;
    }
    let mdat_offset = mdat_offset.expect("rgbw.mp4 contains an mdat box");
    let mut head = raw[..mdat_offset].to_vec();
    let mdat = raw[mdat_offset..].to_vec();
    assert!(shift_stco_offsets(&mut head, LEAD_PAD as u32) > 0, "rgbw.mp4 must have stco offsets");

    let mut lead_free_header = [0u8; 8];
    lead_free_header[..4].copy_from_slice(&(LEAD_PAD as u32).to_be_bytes());
    lead_free_header[4..8].copy_from_slice(b"free");
    let mut trail_free_header = [0u8; 8];
    trail_free_header[..4].copy_from_slice(&(TRAIL_PAD as u32).to_be_bytes());
    trail_free_header[4..8].copy_from_slice(b"free");

    let byte_stream = Arc::new(PaddedMp4Stream {
        head,
        lead_free_header,
        mdat,
        trail_free_header,
        mdat_reads: AtomicUsize::new(0),
    });
    let stream_weak = Arc::downgrade(&byte_stream);
    let mdat_reads_stream = Arc::clone(&byte_stream);
    let v = Player::stream(MediaStream::new(byte_stream));

    let (posters, decoded) = {
        let native = v.shared.native.lock().unwrap();
        let mut slot = native.posters.lock().unwrap();
        slot.want = Some((0.0, Attempt(1)));
        slot.busy = true;
        (native.posters.clone(), native.decoded.clone())
    };

    // After the first poster lands, queue a second poster at 0.5 s while the same worker job
    // is still running, proving the retained generator + delegate serve subsequent seeks too.
    let first_result: Arc<Mutex<Option<(Attempt, PosterDone)>>> = Arc::new(Mutex::new(None));
    let first_result_ref = Arc::clone(&first_result);
    let posters_ref = Arc::clone(&posters);
    let wake_slot: Arc<std::sync::OnceLock<Weak<rune_core::live::Wake>>> =
        Arc::new(std::sync::OnceLock::new());
    let wake_slot_ref = Arc::clone(&wake_slot);
    let wake = rune_core::live::Wake::new(Arc::new(move || {
        // Re-arm the edge-triggered wake like the window host does, because metadata publication
        // (chapters and video streams) wakes windows before the first poster decode lands.
        if let Some(w) = wake_slot_ref.get().and_then(Weak::upgrade) {
            w.take_visible();
        }
        let mut first = first_result_ref.lock().unwrap();
        if first.is_none() {
            let mut slot = posters_ref.lock().unwrap();
            if let Some(done) = slot.done.take() {
                *first = Some(done);
                slot.want = Some((0.5, Attempt(2)));
            }
        }
    }));
    let _ = wake_slot.set(Arc::downgrade(&wake));
    v.shared.wakes.lock().unwrap().push(Arc::downgrade(&wake));

    run_poster_job(PosterJob {
        posters: Arc::clone(&posters),
        clip: Arc::downgrade(&v.shared),
        source: v.shared.source.clone(),
        headers: v.shared.headers.clone(),
        kind: v.shared.kind,
        decoded,
    });

    let (attempt1, res1) = first_result.lock().unwrap().take().expect("first poster decode landed");
    assert_eq!(attempt1, Attempt(1));
    let (frame1, meta1) = res1.expect("first MediaSource::Stream poster decode must succeed");
    let (bf1, pts1) = frame1.expect("video poster must carry a decoded frame");
    assert!(bf1.width > 0 && bf1.height > 0, "first poster must be non-empty");
    assert!(pts1.abs() < 0.05, "first poster PTS near 0.0, got {pts1}");
    assert!(meta1.size.is_some(), "video metadata must report dimensions");

    let (attempt2, res2) = {
        let mut slot = posters.lock().unwrap();
        assert!(!slot.busy, "poster worker must clear busy flag when drained");
        slot.done.take().expect("second poster decode landed")
    };
    assert_eq!(attempt2, Attempt(2));
    let (frame2, _) = res2.expect("second MediaSource::Stream poster decode must succeed");
    let (bf2, pts2) = frame2.expect("second video poster must carry a decoded frame");
    assert!(bf2.width > 0 && bf2.height > 0, "second poster must be non-empty");
    assert!((pts2 - 0.5).abs() < 0.05, "second poster PTS near 0.5, got {pts2}");
    assert_ne!(bf1.planes[0], bf2.planes[0], "second poster must decode a distinct frame");

    assert!(
        mdat_reads_stream.mdat_reads.load(Ordering::SeqCst) > 0,
        "poster decode must read mdat bytes past metadata through the resource-loader delegate"
    );

    // Drop every Rust handle to the stream and verify the AVFoundation generator + loader
    // delegate released their `Arc<dyn ByteStream>` with no retain cycle or leak.
    drop(mdat_reads_stream);
    drop(v);
    drop(wake);
    let start = rune_core::time::now();
    while stream_weak.strong_count() > 0 && start.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        stream_weak.strong_count(),
        0,
        "poster job must release the stream loader delegate with no retain cycle or leak"
    );
}

#[test]
fn output_pixel_format_selects_bgra_only_for_alpha_tracks() {
    use rune_objc::core_video::{
        kCVPixelFormatType_32BGRA, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
    };
    assert_eq!(port::output_pixel_format(false), kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange);
    assert_eq!(port::output_pixel_format(true), kCVPixelFormatType_32BGRA);
}

#[test]
fn unpremultiply_bgra_restores_straight_alpha_and_clamps_noise() {
    let mut bytes = [
        10, 20, 30, 255, // opaque: untouched
        9, 8, 7, 0, // transparent: RGB zeroed
        128, 64, 0, 128, // 50% alpha
        200, 10, 5, 100, // lossy overshoot (c > a): clamped to 255
    ];
    asset::unpremultiply_bgra(&mut bytes);
    assert_eq!(&bytes[0..4], &[10, 20, 30, 255]);
    assert_eq!(&bytes[4..8], &[0, 0, 0, 0]);
    assert_eq!(&bytes[8..12], &[255, 128, 0, 128]);
    assert_eq!(&bytes[12..16], &[255, 26, 13, 100]);
}

#[test]
fn has_alpha_detects_hevc_with_alpha_and_rejects_opaque_mp4() {
    let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rune/tests/fixtures");
    let alpha_src = crate::video::MediaSource::File(fixtures.join("hevc-alpha.mov"));
    let opaque_src = crate::video::MediaSource::File(fixtures.join("rgbw.mp4"));
    let alpha_asset = asset::asset(&alpha_src, &[]).expect("open hevc-alpha.mov");
    let opaque_asset = asset::asset(&opaque_src, &[]).expect("open rgbw.mp4");
    assert!(asset::has_alpha(&alpha_asset), "hevc-alpha.mov must report alpha channel");
    assert!(!asset::has_alpha(&opaque_asset), "rgbw.mp4 must stay opaque");
}

#[test]
fn picture_range_helpers_clamp_gaps_and_break_ties_earlier() {
    assert!(asset::has_picture_at(&[], 1.0));
    assert_eq!(asset::nearest_picture_time(&[], 1.0), 1.0);

    let ranges = [(0.5, 1.5), (2.5, 3.0)];
    assert!(!asset::has_picture_at(&ranges, 0.0));
    assert!(asset::has_picture_at(&ranges, 0.5));
    assert!(asset::has_picture_at(&ranges, 1.2));
    assert!(!asset::has_picture_at(&ranges, 1.5));
    assert!(!asset::has_picture_at(&ranges, 2.0));
    assert!(asset::has_picture_at(&ranges, 2.5));
    assert!(!asset::has_picture_at(&ranges, 3.0));
    assert!(asset::has_picture_at(&ranges, f64::NAN));

    assert_eq!(asset::nearest_picture_time(&ranges, 0.0), 0.5);
    assert_eq!(asset::nearest_picture_time(&ranges, 1.2), 1.2);
    let end_first = asset::nearest_picture_time(&ranges, 1.8);
    assert!(end_first < 1.5 && end_first > 1.499, "got {end_first}");
    // Equidistant between 1.5 and 2.5 prefers the earlier segment.
    let tie = asset::nearest_picture_time(&ranges, 2.0);
    assert!(tie < 1.5 && tie > 1.499, "got {tie}");
    assert_eq!(asset::nearest_picture_time(&ranges, 2.2), 2.5);
    let end_second = asset::nearest_picture_time(&ranges, 4.0);
    assert!(end_second < 3.0 && end_second > 2.999, "got {end_second}");
}

#[test]
fn poster_in_picture_gap_decodes_nearest_frame() {
    // 3 s silent audio with 1 s of video at [0.5, 1.5): red [0.5, 1.0), blue [1.0, 1.5).
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../rune/tests/fixtures/picture-inside-sound.mp4");
    assert!(path.is_file(), "missing fixture: {}", path.display());

    let src = crate::video::MediaSource::File(path.clone());
    let av = asset::asset(&src, &[]).expect("open picture-inside-sound.mp4");
    let ranges = asset::picture_ranges(&av);
    assert_eq!(ranges.len(), 1, "expected one non-empty video segment, got {ranges:?}");
    assert!((ranges[0].0 - 0.5).abs() < 0.05, "start near 0.5, got {ranges:?}");
    assert!((ranges[0].1 - 1.5).abs() < 0.05, "end near 1.5, got {ranges:?}");

    for (at, expect_pts, expect_blue) in [(0.0, 0.5, false), (1.2, 1.2, true), (2.5, 1.45, true)] {
        let player = Player::file(&path);
        let (posters, decoded) = {
            let native = player.shared.native.lock().unwrap();
            let mut slot = native.posters.lock().unwrap();
            slot.want = Some((at, Attempt(1)));
            slot.busy = true;
            (native.posters.clone(), native.decoded.clone())
        };
        run_poster_job(PosterJob {
            posters: Arc::clone(&posters),
            clip: Arc::downgrade(&player.shared),
            source: player.shared.source.clone(),
            headers: Vec::new(),
            kind: player.shared.kind,
            decoded,
        });
        let (_, done) = posters.lock().unwrap().done.take().expect("poster job must answer");
        let (frame, meta) = done.unwrap_or_else(|e| panic!("poster at {at} failed: {e}"));
        let (frame, pts) = frame.expect("video poster must carry a frame");
        assert!(
            (pts - expect_pts).abs() < 0.1,
            "at {at}: expected PTS near {expect_pts}, got {pts}"
        );
        // BGRA byte order: index 0 is blue, index 2 is red.
        let px = &frame.planes[0][..4];
        assert_eq!(px[0] > px[2], expect_blue, "at {at}: unexpected BGRA pixel {px:?}");
        assert!(meta.duration > 2.5, "duration must cover audio track, got {}", meta.duration);
    }
}
