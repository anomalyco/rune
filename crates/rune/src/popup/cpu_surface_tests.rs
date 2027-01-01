//! Unit tests for native popup CPU-renderer fallback selection and `PopupCpuPainter`.

use crate::popup::PopupFallbackReason;
use crate::popup::cpu_surface::{
    PopupCpuPainter, PopupSurfaceKind, has_cpu_renderer, has_surface_renderer_with,
    select_surface_kind,
};
use crate::{Color, Env, Runtime, el};

#[test]
fn select_surface_kind_prefers_gpu_then_cpu_then_no_surface_renderer() {
    assert_eq!(select_surface_kind(true, true), Ok(PopupSurfaceKind::Gpu));
    assert_eq!(select_surface_kind(true, false), Ok(PopupSurfaceKind::Gpu));
    assert_eq!(select_surface_kind(false, true), Ok(PopupSurfaceKind::Cpu));
    assert_eq!(
        select_surface_kind(false, false),
        Err(PopupFallbackReason::NoSurfaceRenderer)
    );

    assert!(has_surface_renderer_with(true, true));
    assert!(has_surface_renderer_with(true, false));
    assert!(has_surface_renderer_with(false, true));
    assert!(!has_surface_renderer_with(false, false));
}

#[test]
fn has_cpu_renderer_matches_cpu_boot_feature_on_desktop() {
    let expected = cfg!(any(
        target_os = "windows",
        target_os = "linux",
        target_os = "macos"
    )) && cfg!(feature = "cpu-boot");
    assert_eq!(has_cpu_renderer(), expected);
}

#[test]
fn popup_cpu_painter_rejects_zero_and_oversized_dimensions() {
    let mut rt = Runtime::new(
        (),
        |_: &(), _| el().w_full().h_full().fill(Color::BLACK),
        (16.0, 16.0),
        Env::new(false, 1.0),
    );
    let _ = rt.frame(0.0);
    let mut painter = PopupCpuPainter::new();
    let mut buf = [0u8; 64];
    let over = PopupCpuPainter::max_texture_dim().saturating_add(1);
    for size in [(0, 16), (16, 0), (0, 0), (over, 16), (16, over)] {
        assert_eq!(
            painter
                .paint_into(rt.core_mut(), size, [0.0; 4], &mut buf, 64, false)
                .err(),
            Some(PopupFallbackReason::InvalidPlacement),
            "size {size:?} must be rejected"
        );
    }
}

#[cfg(feature = "cpu-boot")]
#[test]
fn popup_cpu_painter_renders_solid_and_transparent_frames_and_handles_resize() {
    let mut rt = Runtime::new(
        (),
        |_: &(), _| el().w_full().h_full().fill(Color::BLACK),
        (16.0, 8.0),
        Env::new(false, 1.0),
    );
    rt.core_mut().transparent = true;
    let _ = rt.frame(0.0);

    let mut painter = PopupCpuPainter::new();
    let stride = 16 * 4;
    let mut buf = vec![0x7fu8; stride * 8];
    let first = painter
        .paint_into(rt.core_mut(), (16, 8), [0.0; 4], &mut buf, stride, false)
        .expect("first CPU popup frame");
    assert!(!first.rects.is_empty());
    // Solid opaque black in BGRA8.
    assert_eq!(&buf[0..4], &[0, 0, 0, 255]);
    assert_eq!(&buf[buf.len() - 4..], &[0, 0, 0, 255]);

    // Unchanged retained buffer reports zero dirty tiles.
    let steady = painter
        .paint_into(rt.core_mut(), (16, 8), [0.0; 4], &mut buf, stride, true)
        .expect("steady CPU popup frame");
    assert_eq!(steady.dirty_tiles, 0);

    // Resizing forces a fresh full paint even when `kept` is passed as true.
    let mut empty_rt = Runtime::new((), |_: &(), _| el(), (8.0, 8.0), Env::new(false, 1.0));
    empty_rt.core_mut().transparent = true;
    let _ = empty_rt.frame(0.0);
    let mut small = vec![0xffu8; 8 * 8 * 4];
    let resized = painter
        .paint_into(empty_rt.core_mut(), (8, 8), [0.0; 4], &mut small, 8 * 4, true)
        .expect("resized transparent CPU popup frame");
    assert!(!resized.rects.is_empty());
    assert_eq!(&small[0..4], &[0, 0, 0, 0]);
}

#[cfg(all(
    feature = "cpu-boot",
    any(target_os = "windows", target_os = "linux", target_os = "macos")
))]
#[test]
fn shared_popup_reports_cpu_renderer_when_no_live_gpu_is_attached() {
    use std::cell::Cell;
    use crate::popup::{PopupHost, PopupOutcome, PopupPlacement, PopupSpec};
    use crate::{Cx, El, RendererKind};

    if crate::popup::gpu_surface::has_live_gpu() {
        return;
    }

    struct State {
        host: PopupHost,
        seen: Cell<Option<RendererKind>>,
    }

    fn popup_view(s: &State, cx: &mut Cx<State>) -> El {
        s.seen.set(Some(cx.renderer_kind()));
        el().w_full().h_full().fill(Color::BLACK)
    }

    let mut state = State {
        host: PopupHost::simulated((400.0, 300.0)),
        seen: Cell::new(None),
    };
    let spec = PopupSpec::new(PopupPlacement::at_point(40.0, 40.0, (120.0, 60.0)));
    let outcome = state.host.open_shared(&spec, popup_view);
    assert!(matches!(outcome, PopupOutcome::Native(_)));
    let _ = PopupHost::poll_shared(&mut state, |s| &mut s.host);
    assert_eq!(state.seen.get(), Some(RendererKind::Cpu));
}
