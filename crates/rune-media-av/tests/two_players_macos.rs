//! Off-screen AVFoundation verification of issue #4008: a second video `Player` told to `play()`
//! advances past frame 0 while a previously played `Player` stays paused and kept alive (both
//! pulled while paused and paused off-screen without further pulls), in both looping and
//! non-looping modes, and from both `Loading` and preloaded `Ready` states.
//!
//! Runs on the main thread without opening a window, activating AppKit, or touching a GPU.

mod common;

#[cfg(not(target_os = "macos"))]
fn main() {
    let _ = common::should_run_test("two_players_macos", false);
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn main() {
    use rune_media_av::video::{Clock, enable_playback};
    use rune_media_av::{Player, PlayerState};
    use std::ffi::c_void;
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFRunLoopDefaultMode: *const c_void;
        fn CFRunLoopRunInMode(mode: *const c_void, seconds: f64, return_after_source_handled: u8) -> i32;
    }

    fn pump(secs: f64) {
        // SAFETY: called on the main thread; `kCFRunLoopDefaultMode` is a static CoreFoundation constant.
        unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, secs, 1) };
    }

    fn pull(v: &Player, wake: &Arc<rune_core::live::Wake>) {
        v.surface().pull_video(Clock::Display(rune_core::time::now()), wake, None);
    }

    fn wait_until(what: &str, v: &Player, wake: &Arc<rune_core::live::Wake>, limit: Duration, mut pred: impl FnMut() -> bool) {
        let start = rune_core::time::now();
        while !pred() {
            assert!(
                start.elapsed() < limit,
                "timed out waiting for {what}: state={:?}, time={:.4}, presented={:?}, rev={}",
                v.state(),
                v.time(),
                v.presented_time(),
                v.surface().revision(),
            );
            pump(0.005);
            pull(v, wake);
        }
    }

    if !common::should_run_test("two_players_macos", true) {
        return;
    }

    enable_playback();

    let clip_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../rune/tests/fixtures/rgbw.mp4");
    assert!(clip_path.is_file(), "missing fixture: {}", clip_path.display());

    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_ref = Arc::clone(&wakes);
    let wake = rune_core::live::Wake::new(Arc::new(move || {
        wakes_ref.fetch_add(1, Ordering::Relaxed);
    }));
    let limit = Duration::from_secs(5);

    // 1. Play player 1, pause it and keep a clone alive (pulled while paused -> parked via finish).
    let p1 = Player::file(&clip_path);
    let p1_keep = p1.clone();
    p1.set_looping(true);
    p1.play();
    wait_until("p1 advances", &p1, &wake, limit, || {
        p1.state() == PlayerState::Playing && p1.presented_time().is_some_and(|t| t >= 0.25)
    });
    p1.pause();
    pull(&p1, &wake);
    let p1_time = p1.time();
    let p1_presented = p1.presented_time();
    assert_eq!(p1.state(), PlayerState::Ready);
    assert!(p1.surface().latest().is_some(), "paused player keeps its presented frame");

    // 2. Non-looping player 2 starts while p1 stays paused and kept alive: must advance and end.
    let p2 = Player::file(&clip_path);
    p2.play();
    wait_until("p2 advances past frame 0", &p2, &wake, limit, || {
        p2.state() == PlayerState::Playing && p2.presented_time().is_some_and(|t| t > 0.0) && p2.time() > 0.2
    });
    wait_until("p2 ends", &p2, &wake, limit, || p2.state() == PlayerState::Ended);

    // Paused player 1 kept its state, position, presented timestamp, and last frame intact.
    assert_eq!(p1.state(), PlayerState::Ready);
    assert!((p1.time() - p1_time).abs() < 1e-6);
    assert_eq!(p1.presented_time(), p1_presented);
    assert!(p1.surface().latest().is_some());

    // 3. Repeated feed-style handoffs (off-screen pause via apply(), no pull after pause, looping).
    let mut kept_paused = vec![p1_keep];
    for round in 0..6 {
        let next = Player::file(&clip_path);
        next.set_looping(true);
        if round % 2 == 1 {
            // Exercise starting from preloaded Ready as well as Loading.
            next.preload();
            wait_until(&format!("round {round} preload"), &next, &wake, limit, || {
                next.state() == PlayerState::Ready && next.presented_time().is_some()
            });
        }
        next.play();
        let start_rev = next.surface().revision();
        wait_until(&format!("round {round} advances past frame 0"), &next, &wake, limit, || {
            next.state() == PlayerState::Playing
                && next.time() > 0.25
                && next.presented_time().is_some_and(|t| t > 0.0)
                && next.surface().revision() > start_rev
        });
        // Pause without pulling again (mimics scrolling off-screen in a virtualized feed).
        next.pause();
        kept_paused.push(next);
    }

    // 4. Previously parked player 1 resumes cleanly after its native player was evicted.
    p1.play();
    let rev_before = p1.surface().revision();
    wait_until("p1 resumes and presents new frame", &p1, &wake, limit, || {
        p1.state() == PlayerState::Playing && p1.surface().revision() > rev_before
    });
    p1.pause();

    // 5. Two simultaneously playing players both advance.
    let sim_a = Player::file(&clip_path);
    let sim_b = Player::file(&clip_path);
    sim_a.set_looping(true);
    sim_b.set_looping(true);
    sim_a.play();
    sim_b.play();
    let start = rune_core::time::now();
    while !(sim_a.presented_time().is_some_and(|t| t >= 0.25) && sim_b.presented_time().is_some_and(|t| t >= 0.25)) {
        assert!(
            start.elapsed() < limit,
            "timed out waiting for simultaneous playback: a=({:?},{:?}) b=({:?},{:?})",
            sim_a.state(),
            sim_a.presented_time(),
            sim_b.state(),
            sim_b.presented_time(),
        );
        pump(0.005);
        pull(&sim_a, &wake);
        pull(&sim_b, &wake);
    }
    sim_a.pause();
    sim_b.pause();
    drop(kept_paused);

    // 6. Issue #4176: virtual-list scroll up then back down across 3 kept-alive Players with a
    // paused-on-screen dwell before each play(). Every play must advance within 1.5 s.
    let rot_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../rune/tests/fixtures/quadrants-rot90.mp4");
    let feed_paths = [
        clip_path.as_path(),
        if rot_path.is_file() { rot_path.as_path() } else { clip_path.as_path() },
        clip_path.as_path(),
    ];
    let feed: Vec<Player> = feed_paths.iter().map(Player::file).collect();
    for p in &feed {
        p.set_looping(true);
    }
    let start_limit = Duration::from_millis(1500);
    let order = [0usize, 1, 2, 2, 1, 0, 0, 1, 2, 1, 0];
    for (step_idx, &idx) in order.iter().enumerate() {
        let clip = &feed[idx];
        // Paused on-screen dwell pulls (also releases the previously paused off-screen video early).
        for _ in 0..4 {
            pull(clip, &wake);
            pump(0.005);
        }
        let time_before = clip.time();
        let rev_before = clip.surface().revision();
        clip.play();
        wait_until(
            &format!("feed handoff step {step_idx} clip {idx} advances within 1.5s"),
            clip,
            &wake,
            start_limit,
            || {
                clip.state() == PlayerState::Playing
                    && (clip.time() - time_before).abs() > 0.08
                    && clip.surface().revision() > rev_before
            },
        );
        // Let it advance slightly further before scrolling off-screen without another pull.
        for _ in 0..3 {
            pump(0.005);
            pull(clip, &wake);
        }
        clip.pause();
    }
    drop(feed);

    // 7. Issue #4176: seek(t) right after creating a fresh Player, pause-dwell (poster pull),
    // then play(). Playback must start at/after the target frame (not reset to 0.0 or earlier).
    for trial in 0..4 {
        let target = 0.50;
        let fresh = Player::file(&clip_path);
        fresh.seek(target);
        for _ in 0..4 {
            pull(&fresh, &wake);
            pump(0.005);
        }
        assert!(
            (fresh.time() - target).abs() < 1e-3,
            "trial {trial}: time() drifted during paused dwell: {}",
            fresh.time()
        );
        fresh.play();
        wait_until(
            &format!("trial {trial} seek-on-create plays from >= {target}"),
            &fresh,
            &wake,
            limit,
            || {
                fresh.state() == PlayerState::Playing
                    && !fresh.is_seeking()
                    && fresh.presented_time().is_some_and(|t| t >= target - 0.02)
                    && fresh.time() >= target - 0.02
            },
        );
        let started_at = fresh.time();
        assert!(
            started_at >= target - 0.02,
            "trial {trial}: resumed short of {target}: {started_at}"
        );
        wait_until(
            &format!("trial {trial} seek-on-create advances past {target}"),
            &fresh,
            &wake,
            limit,
            || fresh.time() > target + 0.1 || fresh.state() == PlayerState::Ended,
        );
        fresh.pause();
    }

    // 8. Issue #4221: exact seek() while playing must keep target time/frame and never step back.
    for trial in 0..5 {
        let seek_clip = Player::file(&clip_path);
        seek_clip.play();
        wait_until(
            &format!("trial {trial} live playback starts before seek"),
            &seek_clip,
            &wake,
            limit,
            || seek_clip.state() == PlayerState::Playing && seek_clip.presented_time().is_some(),
        );
        let target = 0.55;
        seek_clip.seek(target);
        let mut min_time = f64::INFINITY;
        let mut max_pres = 0.0_f64;
        let watch_start = rune_core::time::now();
        while watch_start.elapsed() < Duration::from_secs(3) {
            pump(0.01);
            pull(&seek_clip, &wake);
            let t = seek_clip.time();
            if t < min_time {
                min_time = t;
            }
            if !seek_clip.is_seeking()
                && let Some(p) = seek_clip.presented_time()
                && p >= 0.45
            {
                assert!(
                    p + 1e-3 >= max_pres,
                    "trial {trial}: presented_time stepped backwards ({max_pres:.4} -> {p:.4})"
                );
                max_pres = max_pres.max(p);
            }
            if seek_clip.state() == PlayerState::Ended || seek_clip.time() >= 0.85 {
                break;
            }
        }
        assert!(
            min_time >= target - 0.02,
            "trial {trial}: time() dipped below exact seek target {target}: min_time={min_time:.4}"
        );
        assert!(
            seek_clip.state() == PlayerState::Ended || seek_clip.time() >= 0.85,
            "trial {trial}: playback did not continue forward after seek({target}): state={:?}, time={:.4}, pres={:?}",
            seek_clip.state(),
            seek_clip.time(),
            seek_clip.presented_time(),
        );
        seek_clip.pause();
    }

    // 9. Issue #13088: starting playback in a trailing audio-only span (no video segment at 1.8 s)
    // fills the empty surface with the nearest picture instead of playing sound over nothing.
    let gap_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../rune/tests/fixtures/picture-inside-sound.mp4");
    assert!(gap_path.is_file(), "missing fixture: {}", gap_path.display());
    let gap_clip = Player::file(&gap_path);
    gap_clip.set_muted(true);
    gap_clip.preload();
    gap_clip.seek(1.8);
    gap_clip.play();
    wait_until("nearest picture shows during trailing audio-only span", &gap_clip, &wake, limit, || {
        gap_clip.surface().latest().is_some()
    });
    assert!(
        !matches!(gap_clip.state(), PlayerState::Failed(_)),
        "gap clip must not fail: {:?}",
        gap_clip.state()
    );
    let shown = gap_clip.presented_time().expect("gap-fill still records presented_time");
    assert!(
        (shown - 1.45).abs() < 0.15,
        "expected nearest trailing picture near 1.5 s, got {shown}"
    );
    gap_clip.pause();

    println!("two_players_macos: ok");
}
