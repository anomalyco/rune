use super::gpu_frame::{resolve_hdr_peak_nits, validate_biplanar_size, validate_gpu_size};
use super::*;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

const fn assert_send_sync<T: Send + Sync>() {}

#[test]
fn gpu_frame_types_are_send_and_sync() {
    assert_send_sync::<GpuFrame>();
    assert_send_sync::<GpuFrameHandle>();
    assert_send_sync::<GpuFrameContract>();
    assert_eq!(GpuFrame::contract(), NativeSurface::gpu_frame_contract());
}

#[test]
fn contract_table_matches_target_semantics() {
    assert!(GpuFrameContract::MACOS.supported);
    assert!(GpuFrameContract::MACOS.zero_copy);
    assert!(GpuFrameContract::MACOS.release_callback_on_skip);
    assert!(!GpuFrameContract::MACOS.gpu_release_fence);
    assert!(GpuFrameContract::MACOS.oriented);
    assert!(GpuFrameContract::MACOS.producer_acquire_fence);
    assert_eq!(GpuFrameContract::IOS, GpuFrameContract::MACOS);

    assert!(GpuFrameContract::LINUX.supported);
    assert!(!GpuFrameContract::LINUX.zero_copy);
    assert!(GpuFrameContract::LINUX.release_callback_on_skip);
    assert!(!GpuFrameContract::LINUX.gpu_release_fence);
    assert!(GpuFrameContract::LINUX.oriented);
    assert!(GpuFrameContract::LINUX.producer_acquire_fence);

    assert!(GpuFrameContract::WINDOWS.supported);
    assert!(!GpuFrameContract::WINDOWS.zero_copy);
    assert!(GpuFrameContract::WINDOWS.release_callback_on_skip);
    assert!(GpuFrameContract::WINDOWS.gpu_release_fence);
    assert!(GpuFrameContract::WINDOWS.oriented);
    assert!(GpuFrameContract::WINDOWS.producer_acquire_fence);

    assert!(GpuFrameContract::ANDROID.supported);
    assert!(!GpuFrameContract::ANDROID.zero_copy);
    assert!(GpuFrameContract::ANDROID.release_callback_on_skip);
    assert!(!GpuFrameContract::ANDROID.gpu_release_fence);
    assert!(GpuFrameContract::ANDROID.oriented);
    assert!(GpuFrameContract::ANDROID.producer_acquire_fence);

    assert!(GpuFrameContract::WEB.supported);
    assert!(!GpuFrameContract::WEB.zero_copy);
    assert!(GpuFrameContract::WEB.release_callback_on_skip);
    assert!(!GpuFrameContract::WEB.gpu_release_fence);
    assert!(GpuFrameContract::WEB.oriented);
    assert!(!GpuFrameContract::WEB.producer_acquire_fence);

    assert!(!GpuFrameContract::UNSUPPORTED.supported);
    assert!(!GpuFrameContract::UNSUPPORTED.zero_copy);
    assert!(!GpuFrameContract::UNSUPPORTED.release_callback_on_skip);
    assert!(!GpuFrameContract::UNSUPPORTED.gpu_release_fence);
    assert!(!GpuFrameContract::UNSUPPORTED.oriented);
    assert!(!GpuFrameContract::UNSUPPORTED.producer_acquire_fence);

    #[cfg(any(target_os = "macos", target_os = "ios"))]
    assert_eq!(GpuFrameContract::current(), GpuFrameContract::MACOS);
    #[cfg(target_os = "ios")]
    assert_eq!(GpuFrameContract::current(), GpuFrameContract::IOS);
    #[cfg(target_os = "linux")]
    assert_eq!(GpuFrameContract::current(), GpuFrameContract::LINUX);
    #[cfg(target_os = "windows")]
    assert_eq!(GpuFrameContract::current(), GpuFrameContract::WINDOWS);
    #[cfg(target_os = "android")]
    assert_eq!(GpuFrameContract::current(), GpuFrameContract::ANDROID);
    #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
    assert_eq!(GpuFrameContract::current(), GpuFrameContract::WEB);
    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "linux",
        target_os = "windows",
        target_os = "android",
        all(target_arch = "wasm32", target_os = "unknown", feature = "web-video")
    )))]
    assert_eq!(GpuFrameContract::current(), GpuFrameContract::UNSUPPORTED);
}

#[cfg(not(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "linux",
    target_os = "windows",
    target_os = "android",
    all(target_arch = "wasm32", target_os = "unknown", feature = "web-video")
)))]
#[test]
fn unsupported_targets_have_zero_sized_option_gpu_frame() {
    assert_eq!(std::mem::size_of::<Option<GpuFrame>>(), 0);
    assert_eq!(std::mem::size_of::<Option<GpuFrameHandle>>(), 0);
}

#[test]
fn resolve_hdr_peak_nits_gates_on_hdr_transfer_and_stays_lazy() {
    for sdr in [Transfer::Srgb, Transfer::Bt709, Transfer::Linear] {
        let called = AtomicBool::new(false);
        let got = resolve_hdr_peak_nits(sdr, Some(2000.0), || {
            called.store(true, Ordering::SeqCst);
            Some(4000.0)
        });
        assert_eq!(got, None, "{sdr:?} should clear hdr_peak_nits");
        assert!(!called.load(Ordering::SeqCst), "{sdr:?} must not invoke fallback");
    }

    for hdr in [Transfer::Pq, Transfer::Hlg] {
        let called = AtomicBool::new(false);
        let overridden = resolve_hdr_peak_nits(hdr, Some(1500.0), || {
            called.store(true, Ordering::SeqCst);
            Some(4000.0)
        });
        assert_eq!(overridden, Some(1500.0));
        assert!(!called.load(Ordering::SeqCst), "override must skip fallback");

        let from_fallback = resolve_hdr_peak_nits(hdr, None, || {
            called.store(true, Ordering::SeqCst);
            Some(2500.0)
        });
        assert_eq!(from_fallback, Some(2500.0));
        assert!(called.load(Ordering::SeqCst));

        assert_eq!(resolve_hdr_peak_nits(hdr, None, || None), None);
    }
}

#[test]
fn validate_gpu_size_bounds() {
    for bad in [[0, 0], [0, 1], [1, 0], [16385, 1], [1, 16385], [u32::MAX, 16]] {
        let err = validate_gpu_size(bad).unwrap_err();
        assert_eq!(err, "video size must be 1..16384", "size={bad:?}");
    }
    for ok in [[1, 1], [16, 8], [1920, 1080], [16384, 16384]] {
        assert_eq!(validate_gpu_size(ok), Ok(()), "size={ok:?}");
    }
    assert_eq!(validate_biplanar_size(Format::Bgra, [5, 3]), Ok(()));
    assert_eq!(validate_biplanar_size(Format::Rgba16Float, [5, 3]), Ok(()));
    assert_eq!(validate_biplanar_size(Format::Nv12Video, [16, 8]), Ok(()));
    assert_eq!(validate_biplanar_size(Format::P010Full, [16, 8]), Ok(()));
    for odd in [[15, 8], [16, 7], [1, 1]] {
        assert_eq!(
            validate_biplanar_size(Format::Nv12Video, odd).unwrap_err(),
            "NV12/P010 requires even dimensions"
        );
        assert_eq!(
            validate_biplanar_size(Format::P010Video, odd).unwrap_err(),
            "NV12/P010 requires even dimensions"
        );
    }
}

#[test]
fn disarm_if_unique_drops_callback_only_when_unshared() {
    let unique_hits = Arc::new(AtomicUsize::new(0));
    let u = unique_hits.clone();
    let unique = Arc::new(release::ReleaseGuard::new(move || {
        u.fetch_add(1, Ordering::SeqCst);
    }));
    release::disarm_if_unique(unique);
    assert_eq!(unique_hits.load(Ordering::SeqCst), 0);

    let shared_hits = Arc::new(AtomicUsize::new(0));
    let s = shared_hits.clone();
    let shared_a = Arc::new(release::ReleaseGuard::new(move || {
        s.fetch_add(1, Ordering::SeqCst);
    }));
    let shared_b = shared_a.clone();
    release::disarm_if_unique(shared_a);
    assert_eq!(shared_hits.load(Ordering::SeqCst), 0, "sibling keeps guard armed");
    drop(shared_b);
    assert_eq!(shared_hits.load(Ordering::SeqCst), 1, "last sibling fires guard once");
}

#[cfg(any(target_os = "macos", target_os = "ios", target_os = "linux", target_os = "windows"))]
mod platform {
    use super::*;

    const ALL_ORIENTS: [Orient; 8] = [
        Orient::UP,
        Orient::ROTATE_90_CW,
        Orient::ROTATE_180,
        Orient::ROTATE_270_CW,
        Orient::FLIP_H,
        Orient::FLIP_V,
        Orient::TRANSPOSE,
        Orient::TRANSVERSE,
    ];

    #[cfg(any(target_os = "macos", target_os = "ios"))]
    fn make_test_frame(width: u32, height: u32) -> GpuFrame {
        let pb = macos::PixelBuffer::from_bytes(&synthetic(width, height, 1)).unwrap();
        GpuFrame::from(pb)
    }

    #[cfg(target_os = "linux")]
    fn make_dmabuf(width: u32, height: u32) -> linux::Dmabuf {
        use std::os::fd::OwnedFd;
        use std::sync::atomic::AtomicU64;

        static NEXT_TMP: AtomicU64 = AtomicU64::new(0);
        let seq = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir()
            .join(format!("rune-gpu-frame-unit-{}-{seq}.bin", std::process::id()));
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .unwrap();
        let stride = width * 4;
        file.set_len(u64::from(stride) * u64::from(height)).unwrap();
        std::fs::remove_file(&path).unwrap();
        let plane = linux::DmabufPlane {
            fd: OwnedFd::from(file),
            offset: 0,
            stride,
            modifier: linux::DRM_FORMAT_MOD_LINEAR,
        };
        let buffer =
            Arc::new(linux::DmabufBuffer::new(plane, [width, height], linux::DRM_FORMAT_ARGB8888).unwrap());
        linux::Dmabuf::new(buffer)
    }

    #[cfg(target_os = "linux")]
    fn make_test_frame(width: u32, height: u32) -> GpuFrame {
        GpuFrame::from(make_dmabuf(width, height))
    }

    #[cfg(target_os = "windows")]
    fn make_test_frame(width: u32, height: u32) -> GpuFrame {
        GpuFrame::from(windows::SharedTexture::named("rune-gpu-frame-unit", width, height))
    }

    #[test]
    fn builder_defaults_accessors_and_debug() {
        let frame = make_test_frame(16, 8);
        assert_eq!(frame.orient(), Orient::UP);
        assert_eq!(frame.color(), None);
        assert_eq!(frame.hdr_peak_nits(), None);
        assert_eq!(frame.size(), Some([16, 8]));
        assert_eq!(frame.upright_size(), Some([16, 8]));
        assert!(!format!("{:?}", frame.handle()).is_empty());

        let custom = ColorInfo {
            matrix: Matrix::Bt2020,
            transfer: Transfer::Pq,
            gamut: ColorGamut::Bt2020,
        };
        let configured = frame
            .with_orient(Orient::ROTATE_90_CW)
            .with_color(custom)
            .with_hdr_peak_nits(f32::NAN);
        assert_eq!(configured.orient(), Orient::ROTATE_90_CW);
        assert_eq!(configured.color(), Some(custom));
        assert_eq!(configured.hdr_peak_nits(), Some(DEFAULT_HDR_PEAK_NITS));
        assert_eq!(configured.size(), Some([16, 8]));
        assert_eq!(configured.upright_size(), Some([8, 16]));
        let dbg = format!("{configured:?}");
        assert!(dbg.contains("GpuFrame"), "unexpected Debug output: {dbg}");
        assert!(dbg.contains("has_release: false"), "unexpected Debug output: {dbg}");
    }

    #[test]
    fn push_gpu_frame_publishes_all_eight_orients_and_oriented_overrides() {
        let surface = NativeSurface::new();
        let wakes = Arc::new(AtomicUsize::new(0));
        let w = wakes.clone();
        surface.set_waker(Arc::new(move || {
            w.fetch_add(1, Ordering::SeqCst);
        }));

        let mut prev_rev = surface.revision();
        for (idx, &orient) in ALL_ORIENTS.iter().enumerate() {
            let id = idx as u64 + 1;
            let frame = make_test_frame(16, 8).with_orient(orient);
            surface.push_gpu_frame(frame, id).unwrap();
            let latest = surface.latest().unwrap();
            assert_eq!(latest.id, id);
            assert_eq!(latest.size, [16, 8]);
            assert_eq!(latest.orient, orient);
            let rev = surface.revision();
            assert!(rev > prev_rev);
            prev_rev = rev;
        }
        assert_eq!(wakes.load(Ordering::SeqCst), ALL_ORIENTS.len());

        let overridden = make_test_frame(16, 8).with_orient(Orient::ROTATE_90_CW);
        surface.push_gpu_frame_oriented(overridden, 99, Orient::TRANSVERSE).unwrap();
        let latest = surface.latest().unwrap();
        assert_eq!(latest.id, 99);
        assert_eq!(latest.orient, Orient::TRANSVERSE);
        assert_eq!(wakes.load(Ordering::SeqCst), ALL_ORIENTS.len() + 1);
    }

    #[test]
    fn push_gpu_frame_applies_color_and_hdr_peak_nits_overrides() {
        let surface = NativeSurface::new();
        let pq = ColorInfo {
            matrix: Matrix::Bt2020,
            transfer: Transfer::Pq,
            gamut: ColorGamut::Bt2020,
        };
        let frame = make_test_frame(16, 8).with_color(pq).with_hdr_peak_nits(1500.0);
        surface.push_gpu_frame(frame, 1).unwrap();
        let latest = surface.latest().unwrap();
        assert_eq!(latest.color, pq);
        assert_eq!(latest.hdr_peak_nits, Some(1500.0));

        let sdr = ColorInfo {
            matrix: Matrix::Bt709,
            transfer: Transfer::Srgb,
            gamut: ColorGamut::DisplayP3,
        };
        let sdr_frame = make_test_frame(16, 8).with_color(sdr).with_hdr_peak_nits(1500.0);
        surface.push_gpu_frame(sdr_frame, 2).unwrap();
        let latest = surface.latest().unwrap();
        assert_eq!(latest.color, sdr);
        assert_eq!(latest.hdr_peak_nits, None);
    }

    #[test]
    fn invalid_orient_rejected_without_replacing_slot_and_fires_release() {
        let surface = NativeSurface::new();
        surface.push_gpu_frame(make_test_frame(16, 8), 1).unwrap();
        let rev = surface.revision();

        let released = Arc::new(AtomicUsize::new(0));
        let r = released.clone();
        let bad = make_test_frame(16, 8)
            .with_orient(Orient([2, 0, 0, 1]))
            .on_release(move || {
                r.fetch_add(1, Ordering::SeqCst);
            });
        let err = surface.push_gpu_frame(bad, 2).unwrap_err();
        assert!(err.contains("orientation"), "unexpected error: {err}");
        assert_eq!(surface.latest().unwrap().id, 1);
        assert_eq!(surface.revision(), rev);
        assert_eq!(released.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn on_release_fires_once_on_drop_replace_clear_and_surface_drop() {
        // 1. Unpushed drop + chained replacement disarms prior callback.
        let first = Arc::new(AtomicUsize::new(0));
        let second = Arc::new(AtomicUsize::new(0));
        let (f, s) = (first.clone(), second.clone());
        let frame = make_test_frame(16, 8)
            .on_release(move || {
                f.fetch_add(1, Ordering::SeqCst);
            })
            .on_release(move || {
                s.fetch_add(1, Ordering::SeqCst);
            });
        assert_eq!(first.load(Ordering::SeqCst), 0);
        assert_eq!(second.load(Ordering::SeqCst), 0);
        drop(frame);
        assert_eq!(first.load(Ordering::SeqCst), 0, "chained on_release must disarm prior");
        assert_eq!(second.load(Ordering::SeqCst), 1);

        // 2. Superseded push, clear, and surface drop all fire outside NativeSurface's mutex.
        let order = Arc::new(Mutex::new(Vec::new()));
        let surface = NativeSurface::new();
        let push_tagged = |id: u64| {
            let order = order.clone();
            let weak_state = Arc::downgrade(&surface.0);
            let frame = make_test_frame(16, 8).on_release(move || {
                let unlocked = weak_state.upgrade().is_none_or(|state| state.try_lock().is_ok());
                order.lock().unwrap().push((id, unlocked));
            });
            surface.push_gpu_frame(frame, id).unwrap();
        };

        push_tagged(1);
        assert!(order.lock().unwrap().is_empty());
        push_tagged(2);
        assert_eq!(*order.lock().unwrap(), [(1, true)]);
        surface.clear();
        assert_eq!(*order.lock().unwrap(), [(1, true), (2, true)]);
        push_tagged(3);
        assert_eq!(*order.lock().unwrap(), [(1, true), (2, true)]);
        drop(surface);
        assert_eq!(*order.lock().unwrap(), [(1, true), (2, true), (3, true)]);
    }

    #[test]
    fn on_release_panic_is_caught_on_drop_and_replace() {
        let frame = make_test_frame(16, 8).on_release(|| panic!("boom on drop"));
        drop(frame);

        let surface = NativeSurface::new();
        surface
            .push_gpu_frame(make_test_frame(16, 8).on_release(|| panic!("boom on replace")), 1)
            .unwrap();
        surface
            .push_gpu_frame(make_test_frame(16, 8).on_release(|| panic!("boom on clear")), 2)
            .unwrap();
        surface.clear();
        assert!(surface.latest().is_none());
    }

    #[test]
    fn into_handle_transfers_on_release_without_premature_fire() {
        let hits = Arc::new(AtomicUsize::new(0));
        let h = hits.clone();
        let handle = make_test_frame(16, 8)
            .on_release(move || {
                h.fetch_add(1, Ordering::SeqCst);
            })
            .into_handle();
        assert_eq!(hits.load(Ordering::SeqCst), 0, "into_handle must not fire early");
        drop(handle);
        assert_eq!(hits.load(Ordering::SeqCst), 1, "dropping extracted handle fires once");
    }

    #[cfg(any(target_os = "macos", target_os = "ios"))]
    #[test]
    #[allow(unsafe_code)]
    fn macos_null_iosurface_rejected_and_prior_release_disarmed() {
        // SAFETY: passing null specifically exercises the null-pointer rejection path.
        let err = unsafe { GpuFrame::from_iosurface(std::ptr::null_mut(), ColorInfo::default()) }
            .unwrap_err();
        assert!(err.contains("null"), "unexpected error: {err}");

        let prior = Arc::new(AtomicUsize::new(0));
        let next = Arc::new(AtomicUsize::new(0));
        let (p, n) = (prior.clone(), next.clone());
        let pb = macos::PixelBuffer::from_bytes(&synthetic(16, 8, 1)).unwrap().on_release(move || {
            p.fetch_add(1, Ordering::SeqCst);
        });
        let surface = NativeSurface::new();
        surface
            .push_gpu_frame(
                GpuFrame::from_pixel_buffer(pb).on_release(move || {
                    n.fetch_add(1, Ordering::SeqCst);
                }),
                1,
            )
            .unwrap();
        surface.clear();
        assert_eq!(prior.load(Ordering::SeqCst), 0);
        assert_eq!(next.load(Ordering::SeqCst), 1);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_size_validation_and_shared_texture_on_release_clones() {
        let surface = NativeSurface::new();
        surface.push_gpu_frame(make_test_frame(16, 8), 1).unwrap();
        for bad in [[0, 8], [8, 0], [16385, 8], [8, 16385]] {
            let released = Arc::new(AtomicUsize::new(0));
            let r = released.clone();
            let frame = GpuFrame::from_shared_texture(
                windows::SharedTexture::named("bad-size", bad[0], bad[1]).release_fence("f", 2),
            )
            .on_release(move || {
                r.fetch_add(1, Ordering::SeqCst);
            });
            assert!(surface.push_gpu_frame(frame, 2).is_err(), "size={bad:?}");
            assert_eq!(released.load(Ordering::SeqCst), 1, "rejected frame must release");
        }
        assert_eq!(surface.latest().unwrap().id, 1);

        // Chained on_release on a unique SharedTexture disarms the earlier callback; cloning
        // preserves the earlier callback on the sibling.
        let a_hits = Arc::new(AtomicUsize::new(0));
        let b_hits = Arc::new(AtomicUsize::new(0));
        let (a, b) = (a_hits.clone(), b_hits.clone());
        let tex_a = windows::SharedTexture::named("clone-test", 8, 8).on_release(move || {
            a.fetch_add(1, Ordering::SeqCst);
        });
        assert!(format!("{tex_a:?}").contains("has_on_release: true"));
        let tex_b = tex_a.clone().on_release(move || {
            b.fetch_add(1, Ordering::SeqCst);
        });
        drop(tex_a);
        assert_eq!(a_hits.load(Ordering::SeqCst), 1);
        assert_eq!(b_hits.load(Ordering::SeqCst), 0);
        drop(tex_b);
        assert_eq!(b_hits.load(Ordering::SeqCst), 1);

        let disarmed = Arc::new(AtomicUsize::new(0));
        let kept = Arc::new(AtomicUsize::new(0));
        let (d, k) = (disarmed.clone(), kept.clone());
        let replaced = windows::SharedTexture::named("replace-test", 8, 8)
            .on_release(move || {
                d.fetch_add(1, Ordering::SeqCst);
            })
            .on_release(move || {
                k.fetch_add(1, Ordering::SeqCst);
            });
        drop(replaced);
        assert_eq!(disarmed.load(Ordering::SeqCst), 0);
        assert_eq!(kept.load(Ordering::SeqCst), 1);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_preserves_dmabuf_color_and_replaces_on_read() {
        let surface = NativeSurface::new();
        let p3 = ColorInfo {
            matrix: Matrix::Bt709,
            transfer: Transfer::Srgb,
            gamut: ColorGamut::DisplayP3,
        };
        let old_read = Arc::new(AtomicUsize::new(0));
        let new_rel = Arc::new(AtomicUsize::new(0));
        let (o, n) = (old_read.clone(), new_rel.clone());
        let dmabuf = make_dmabuf(16, 8).with_color(p3).on_read(move |_| {
            o.fetch_add(1, Ordering::SeqCst);
        });
        surface
            .push_gpu_frame(
                GpuFrame::from_dmabuf(dmabuf).on_release(move || {
                    n.fetch_add(1, Ordering::SeqCst);
                }),
                1,
            )
            .unwrap();
        assert_eq!(surface.latest().unwrap().color, p3);
        surface.clear();
        assert_eq!(old_read.load(Ordering::SeqCst), 0);
        assert_eq!(new_rel.load(Ordering::SeqCst), 1);

        // Dmabuf::with_hdr_peak_nits flows through both push_dmabuf and push_gpu_frame (for PQ/HLG).
        let hdr_pq = ColorInfo {
            matrix: Matrix::Bt2020,
            transfer: Transfer::Pq,
            gamut: ColorGamut::Bt2020,
        };
        let hdr_buf = make_dmabuf(16, 8).with_color(hdr_pq).with_hdr_peak_nits(1800.0);
        assert_eq!(hdr_buf.hdr_peak_nits(), Some(1800.0));
        surface.push_dmabuf(hdr_buf, 2).unwrap();
        assert_eq!(surface.latest().unwrap().hdr_peak_nits, Some(1800.0));

        let hdr_buf2 = make_dmabuf(16, 8).with_color(hdr_pq).with_hdr_peak_nits(1200.0);
        surface.push_gpu_frame(GpuFrame::from_dmabuf(hdr_buf2), 3).unwrap();
        assert_eq!(surface.latest().unwrap().hdr_peak_nits, Some(1200.0));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_shared_texture_nv12_p010_color_peak_nits_and_odd_dim_rejection() {
        let surface = NativeSurface::new();
        let hdr = ColorInfo {
            matrix: Matrix::Bt2020,
            transfer: Transfer::Pq,
            gamut: ColorGamut::Bt2020,
        };
        let tex = windows::SharedTexture::named("hdr-p010", 16, 8)
            .with_format(Format::P010Video)
            .with_full_range(true)
            .with_color(hdr)
            .with_hdr_peak_nits(3000.0)
            .array_slice(2);
        assert_eq!(tex.format(), Format::P010Full);
        assert_eq!(tex.color(), hdr);
        assert_eq!(tex.hdr_peak_nits(), Some(3000.0));
        assert_eq!(tex.array_slice_index(), 2);

        surface.push_shared(tex.clone(), 10).unwrap();
        let f = surface.latest().unwrap();
        assert_eq!(f.format, Format::P010Full);
        assert_eq!(f.color, hdr);
        assert_eq!(f.hdr_peak_nits, Some(3000.0));

        // GpuFrame honors SharedTexture's format/color/peak_nits and allows overriding peak_nits.
        surface.push_gpu_frame(GpuFrame::from_shared_texture(tex).with_hdr_peak_nits(1500.0), 11).unwrap();
        let f = surface.latest().unwrap();
        assert_eq!(f.format, Format::P010Full);
        assert_eq!(f.hdr_peak_nits, Some(1500.0));

        // Odd dimensions are rejected for NV12/P010 and still fire on_release.
        let released = Arc::new(AtomicUsize::new(0));
        let r = released.clone();
        let odd = windows::SharedTexture::named("odd-nv12", 15, 8)
            .with_format(Format::Nv12Video)
            .on_release(move || {
                r.fetch_add(1, Ordering::SeqCst);
            });
        assert!(surface.push_shared(odd, 12).unwrap_err().contains("even dimensions"));
        assert_eq!(released.load(Ordering::SeqCst), 1);
    }
}
