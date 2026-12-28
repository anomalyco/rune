//! Off-screen AVFoundation verification of issue #13069: live macOS playback preserves the alpha
//! channel and premultiplied-alpha tag of HEVC-with-Alpha `.mov` clips (matching headless virtual
//! decoding) across play, pause, seek, rate changes, `file://` URLs, and native `AVPlayerLooper`
//! looping, while opaque H.264 clips stay on the NV12 fast path.
//!
//! Runs on the main thread without opening a window, activating AppKit, or touching a GPU.

mod common;

#[cfg(not(target_os = "macos"))]
fn main() {
    let _ = common::should_run_test("hevc_alpha_macos", false);
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn main() {
    if !common::should_run_test("hevc_alpha_macos", true) {
        return;
    }

    use rune_media_av::video::{Clock, enable_playback};
    use rune_media_av::{Player, PlayerState};
    use rune_media_surface::native_surface::{Format, Frame};
    use rune_objc::core_video::CVPixelBufferLockFlags;
    use std::ffi::c_void;
    use std::path::Path;
    use std::sync::Arc;
    use std::time::Duration;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFRunLoopDefaultMode: *const c_void;
        fn CFRunLoopRunInMode(
            mode: *const c_void,
            seconds: f64,
            return_after_source_handled: u8,
        ) -> i32;
    }

    fn pump(secs: f64) {
        // SAFETY: called on the main thread; `kCFRunLoopDefaultMode` is a static CoreFoundation constant.
        unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, secs, 1) };
    }

    fn pull(v: &Player, wake: &Arc<rune_core::live::Wake>) {
        v.surface().pull_video(Clock::Display(rune_core::time::now()), wake, None);
    }

    fn wait_until(
        what: &str,
        v: &Player,
        wake: &Arc<rune_core::live::Wake>,
        limit: Duration,
        mut pred: impl FnMut() -> bool,
    ) {
        let start = rune_core::time::now();
        while !pred() {
            assert!(
                start.elapsed() < limit,
                "timed out waiting for {what}: state={:?}, time={:?}, presented={:?}, seeking={}",
                v.state(),
                v.time(),
                v.presented_time(),
                v.is_seeking(),
            );
            pump(0.005);
            pull(v, wake);
        }
    }

    /// Reads BGRA pixels at `(corner, semi_ring, center)` from a 64x64 `hevc-alpha.mov` frame.
    fn sample_alpha_frame(label: &str, frame: &Frame) -> ([u8; 4], [u8; 4], [u8; 4]) {
        assert_eq!(frame.format, Format::Bgra, "{label}: expected BGRA output");
        assert_eq!(frame.size, [64, 64], "{label}: expected 64x64 frame");
        assert!(
            frame.is_premultiplied_alpha(),
            "{label}: expected kCVImageBufferAlphaChannelMode_PremultipliedAlpha"
        );
        let pb = frame
            .pixel_buffer()
            .unwrap_or_else(|| panic!("{label}: expected IOSurface-backed PixelBuffer"));
        let cv = pb.cv_pixel_buffer();
        // SAFETY: `cv` is a live, immutable decoded `CVPixelBuffer`; unlocked before returning.
        let status = unsafe { cv.lock_base_address(CVPixelBufferLockFlags::ReadOnly) };
        assert_eq!(status, 0, "{label}: CVPixelBufferLockBaseAddress failed");
        let stride = cv.bytes_per_row();
        // SAFETY: `cv` is locked read-only and `(x, y)` coordinates are within 64x64 BGRA bounds.
        let base = unsafe { cv.base_address() }.cast::<u8>().cast_const();
        assert!(!base.is_null() && stride >= 64 * 4, "{label}: invalid BGRA mapping");
        let px = |x: usize, y: usize| -> [u8; 4] {
            // SAFETY: `y < 64`, `x < 64`, and `stride >= 64 * 4`.
            unsafe {
                let p = base.add(y * stride + x * 4);
                [*p, *p.add(1), *p.add(2), *p.add(3)]
            }
        };
        let corner = px(4, 4);
        let semi = px(20, 32);
        let center = px(32, 32);
        // SAFETY: balances the successful `lock_base_address` above.
        unsafe {
            let _ = cv.unlock_base_address(CVPixelBufferLockFlags::ReadOnly);
        }
        assert!(corner[3] <= 2, "{label}: corner must be transparent, got {corner:?}");
        assert!(
            semi[3].abs_diff(128) <= 12,
            "{label}: ring must be semi-transparent (~128), got {semi:?}"
        );
        assert!(center[3] >= 250, "{label}: center must be opaque, got {center:?}");
        (corner, semi, center)
    }

    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../rune/tests/fixtures");
    let alpha_path = fixtures.join("hevc-alpha.mov");
    let opaque_path = fixtures.join("rgbw.mp4");
    let wake = rune_core::live::Wake::new(Arc::new(|| {}));

    // 1. Headless (virtual clock) baseline at t = 0.0.
    let headless = Player::file(&alpha_path);
    headless
        .surface()
        .pull_video(Clock::Virtual(0.0), &wake, None)
        .expect("headless pull");
    let headless_frame = headless.surface().latest().expect("headless frame 0");
    let (h_corner, h_semi, h_center) = sample_alpha_frame("headless t=0", &headless_frame);
    drop(headless);

    enable_playback();

    // 2. Opaque H.264 clip stays on the fast NV12 live path.
    let opaque = Player::file(&opaque_path);
    opaque.play();
    wait_until("opaque initial frame", &opaque, &wake, Duration::from_secs(10), || {
        opaque.presented_time().is_some() && opaque.state() == PlayerState::Playing
    });
    let opaque_frame = opaque.surface().latest().expect("opaque live frame");
    assert_eq!(opaque_frame.format, Format::Nv12Video, "opaque clip must keep NV12");
    assert!(!opaque_frame.is_premultiplied_alpha());
    drop(opaque);

    // 3. Live HEVC-with-Alpha: play, pause, seek, rate, and parity with headless at t = 0.0.
    let live = Player::file(&alpha_path);
    live.play();
    wait_until("alpha initial frame", &live, &wake, Duration::from_secs(10), || {
        live.presented_time().is_some() && live.state() == PlayerState::Playing
    });
    let first = live.surface().latest().expect("alpha live frame");
    sample_alpha_frame("live initial", &first);

    live.pause();
    pull(&live, &wake);
    pump(0.02);
    pull(&live, &wake);
    assert_eq!(live.state(), PlayerState::Ready);

    // Seek to frame 2 (0.5 s, blue center) and verify alpha + color change.
    live.seek(0.5);
    pull(&live, &wake);
    wait_until("alpha seek 0.5", &live, &wake, Duration::from_secs(5), || {
        !live.is_seeking() && live.presented_time().is_some_and(|p| (p - 0.5).abs() < 0.05)
    });
    let (_, _, c_blue) = sample_alpha_frame("live seek 0.5", &live.surface().latest().unwrap());
    assert!(c_blue[0] > 180 && c_blue[2] < 60, "expected blue center at 0.5s, got {c_blue:?}");

    // Seek back to frame 0 (0.0 s, red center) and check parity with headless decode.
    live.seek(0.0);
    pull(&live, &wake);
    wait_until("alpha seek 0.0", &live, &wake, Duration::from_secs(5), || {
        !live.is_seeking() && live.presented_time().is_some_and(|p| p.abs() < 0.05)
    });
    let (l_corner, l_semi, l_center) =
        sample_alpha_frame("live seek 0.0", &live.surface().latest().unwrap());
    for i in 0..4 {
        assert!(l_corner[i].abs_diff(h_corner[i]) <= 2, "corner parity: {l_corner:?} vs {h_corner:?}");
        assert!(l_semi[i].abs_diff(h_semi[i]) <= 4, "semi parity: {l_semi:?} vs {h_semi:?}");
        assert!(l_center[i].abs_diff(h_center[i]) <= 4, "center parity: {l_center:?} vs {h_center:?}");
    }

    // Resume at 2x rate and confirm subsequent frames keep BGRA + alpha.
    let rev_before = live.surface().revision();
    live.set_rate(2.0);
    live.play();
    wait_until("alpha 2x advance", &live, &wake, Duration::from_secs(5), || {
        live.surface().revision() > rev_before && live.presented_time().is_some_and(|p| p >= 0.2)
    });
    sample_alpha_frame("live rate 2x", &live.surface().latest().unwrap());
    drop(live);

    // 4. Native `AVPlayerLooper` looping preserves BGRA + alpha across the loop seam.
    let looped = Player::file(&alpha_path);
    looped.set_looping(true);
    looped.set_rate(2.0);
    looped.play();
    let mut saw_late = false;
    let mut wrapped = false;
    wait_until("alpha loop wrap", &looped, &wake, Duration::from_secs(10), || {
        if let Some(pts) = looped.presented_time() {
            if pts >= 0.45 {
                saw_late = true;
            } else if saw_late && pts < 0.3 {
                wrapped = true;
            }
        }
        wrapped
    });
    sample_alpha_frame("live after loop wrap", &looped.surface().latest().unwrap());
    drop(looped);

    // 5. `Player::url` (`MediaSource::Url`) preserves BGRA + alpha.
    let file_url = format!("file://{}", alpha_path.canonicalize().unwrap().display());
    let via_url = Player::url(&file_url);
    via_url.play();
    wait_until("alpha url frame", &via_url, &wake, Duration::from_secs(10), || {
        via_url.presented_time().is_some() && via_url.state() == PlayerState::Playing
    });
    sample_alpha_frame("live file url", &via_url.surface().latest().unwrap());
    drop(via_url);

    println!("hevc_alpha_macos: ok");
}
