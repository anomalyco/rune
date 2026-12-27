use super::{NextCpuFrame, clear_corners, linux_cpu_frame_covered, next_cpu_frame};
use crate::window::cpu_first::frame_host::note_cpu_frame_rest;
use crate::window::state::rest::{REST_AFTER, SUSTAINED_TRIM_AFTER};
use crate::window::state::{Cover, Life, Rest, Sight};

const W: u32 = 64;
const H: u32 = 48;
const STRIDE: usize = W as usize * 4 + 16;

fn frame() -> Vec<u8> { vec![200; STRIDE * H as usize] }

fn pixel(bytes: &[u8], x: u32, y: u32) -> [u8; 4] {
    let at = y as usize * STRIDE + x as usize * 4;
    [bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]
}

const ALL: [[u32; 4]; 1] = [[0, 0, W, H]];

#[test]
fn square_corners_change_nothing() {
    let mut bytes = frame();
    clear_corners(&mut bytes, STRIDE, (W, H), 0., &ALL);
    assert_eq!(bytes, frame());
}

#[test]
fn outside_the_arcs_composites_nothing_and_inside_keeps_its_pixels() {
    let mut bytes = frame();
    clear_corners(&mut bytes, STRIDE, (W, H), 12., &ALL);
    // All four outer corner pixels are outside their arcs by more than a pixel.
    assert_eq!(pixel(&bytes, 0, 0), [0; 4]);
    assert_eq!(pixel(&bytes, W - 1, 0), [0; 4]);
    assert_eq!(pixel(&bytes, 0, H - 1), [0; 4]);
    assert_eq!(pixel(&bytes, W - 1, H - 1), [0; 4]);
    // On the edges where the arcs meet them, and everywhere inside, nothing changes.
    for (x, y) in [
        (12, 0), (0, 12), (W - 13, 0), (W - 1, 12), (6, 6), (W / 2, 0),
        (12, H - 1), (0, H - 13), (W - 13, H - 1), (W - 1, H - 13), (6, H - 6), (W / 2, H - 1),
    ] {
        assert_eq!(pixel(&bytes, x, y), [200; 4], "({x}, {y})");
    }
    // The row padding past the frame's width is no pixel.
    assert!(bytes.chunks(STRIDE).all(|row| row[W as usize * 4..].iter().all(|&b| b == 200)));
}

#[test]
fn a_pixel_the_arc_crosses_keeps_part_of_colour_and_alpha_alike() {
    let mut bytes = frame();
    clear_corners(&mut bytes, STRIDE, (W, H), 12., &ALL);
    for y in [0, H - 1] {
        let crossed: Vec<_> = (0..12).map(|x| pixel(&bytes, x, y)).filter(|p| p[0] != 0 && p[0] != 200).collect();
        assert!(!crossed.is_empty(), "row {y} must have antialiased arc pixels");
        assert!(crossed.iter().all(|p| p.iter().all(|&b| b == p[0])));
    }
}

#[test]
fn all_four_corners_mirror_each_other() {
    let mut bytes = frame();
    clear_corners(&mut bytes, STRIDE, (W, H), 12., &ALL);
    for y in 0..12 {
        for x in 0..12 {
            let tl = pixel(&bytes, x, y);
            assert_eq!(tl, pixel(&bytes, W - 1 - x, y), "TL vs TR ({x}, {y})");
            assert_eq!(tl, pixel(&bytes, x, H - 1 - y), "TL vs BL ({x}, {y})");
            assert_eq!(tl, pixel(&bytes, W - 1 - x, H - 1 - y), "TL vs BR ({x}, {y})");
        }
    }
}

#[test]
fn only_pixels_the_frame_painted_are_cleared_and_once() {
    let mut bytes = frame();
    // The frame repainted the top-left and bottom-left corner tiles alone.
    let left = [[0, 0, 16, 16], [0, H - 16, 16, H]];
    clear_corners(&mut bytes, STRIDE, (W, H), 12., &left);
    assert_eq!(pixel(&bytes, 0, 0), [0; 4]);
    assert_eq!(pixel(&bytes, 0, H - 1), [0; 4]);
    assert_eq!(pixel(&bytes, W - 1, 0), [200; 4]);
    assert_eq!(pixel(&bytes, W - 1, H - 1), [200; 4]);
    // A later frame that repaints nothing leaves the cleared pixels as they are.
    let once = bytes.clone();
    clear_corners(&mut bytes, STRIDE, (W, H), 12., &[]);
    assert_eq!(bytes, once);
}

#[test]
fn a_radius_between_pixels_clears_no_pixel_whose_centre_is_past_the_arcs_centre() {
    let mut bytes = frame();
    clear_corners(&mut bytes, STRIDE, (W, H), 7.5, &ALL);
    assert_eq!(pixel(&bytes, 0, 0), [0; 4]);
    assert_eq!(pixel(&bytes, 8, 0), [200; 4]);
    assert_eq!(pixel(&bytes, 0, 8), [200; 4]);
    assert_eq!(pixel(&bytes, 0, H - 1), [0; 4]);
    assert_eq!(pixel(&bytes, 8, H - 1), [200; 4]);
    assert_eq!(pixel(&bytes, 0, H - 9), [200; 4]);
}

#[test]
fn next_cpu_frame_requests_redraw_when_paced_and_not_idle() {
    assert_eq!(next_cpu_frame(true, true), NextCpuFrame::Idle);
    assert_eq!(next_cpu_frame(true, false), NextCpuFrame::Idle);
    assert_eq!(
        next_cpu_frame(false, true),
        NextCpuFrame::RequestRedraw,
        "Wayland CPU-first frame must request_redraw when not idle so frame callback delivers the follow-up redraw"
    );
    assert_eq!(next_cpu_frame(false, false), NextCpuFrame::Backoff);
}

#[test]
fn minimized_or_hidden_x11_expose_skips_and_does_not_emit_rest_drew() {
    let seen = Life::Shown { sight: Sight::Seen };
    let occluded = Life::Shown { sight: Sight::Seen.step(Cover::System, true) };
    let mut rest = Rest::default();
    let t0 = crate::time::now();

    // Minimized or hidden windows always skip as covered even with a pending X11 Expose.
    for (life, minimized) in [
        (seen, true),
        (occluded, true),
        (Life::Hidden { at: 1 }, false),
        (Life::Unopened, false),
        (Life::Finished, false),
    ] {
        assert!(linux_cpu_frame_covered(life, minimized, true));
        assert!(linux_cpu_frame_covered(life, minimized, false));
        // Skipped frames never present and must not emit `RestEvent::Drew`.
        assert!(!note_cpu_frame_rest(&mut rest, false, false, t0, false));
        assert_eq!(rest, Rest::Rested);
    }

    // Occluded shown window skips without Expose, but draws and arms Rest when X11 exposes it.
    assert!(linux_cpu_frame_covered(occluded, false, false));
    assert!(!linux_cpu_frame_covered(occluded, false, true));
    assert!(!linux_cpu_frame_covered(seen, false, false));
    assert!(note_cpu_frame_rest(&mut rest, false, true, t0, false));
    assert_eq!(
        rest,
        Rest::Drawing {
            due: t0 + REST_AFTER,
            soft_due: t0 + SUSTAINED_TRIM_AFTER,
        }
    );
}

#[test]
fn hidden_x11_cpu_open_stays_unopened_with_zero_redraw_until_reveal() {
    use super::CpuOpen;
    use crate::window::CpuFirst;
    use crate::window::state::{Found, Reveal, RevealEffect, found_for_window};

    assert!(CpuFirst::linux_can_open_on_cpu(false, false));
    assert!(!CpuFirst::linux_can_open_on_cpu(false, true));

    let open = CpuOpen { built: false, visible: false, own_frame: false, forced_native_frame: false };
    assert!(!open.visible);

    // Hidden X11 CPU-first startup leaves `host.life` at `Life::Unopened` and emits no redraw.
    let mut life = Life::Unopened;
    let mut rest = Rest::default();
    let t0 = crate::time::now();
    assert!(!life.shown());
    assert!(linux_cpu_frame_covered(life, false, false));
    assert!(linux_cpu_frame_covered(life, false, true));
    assert!(!note_cpu_frame_rest(&mut rest, false, false, t0, false));
    assert_eq!(rest, Rest::Rested);

    // Existing hidden X11 CPU window resolves as `Found::Hidden`, never `Found::Missing`.
    let found = found_for_window(life, false, false, false);
    assert_eq!(found, Found::Hidden { minimized: false });

    // `Reveal::Show` orders the window in, marks it shown/live, and schedules a redraw without focus.
    let show_effects: Vec<_> = Reveal::Show.effects(found).into_iter().collect();
    assert!(show_effects.contains(&RevealEffect::OrderIn { focus: false }));
    assert!(show_effects.contains(&RevealEffect::Shown { live: true }));
    assert!(show_effects.contains(&RevealEffect::Redraw));
    assert!(!show_effects.contains(&RevealEffect::Focus));
    assert!(!show_effects.contains(&RevealEffect::Create));

    // `Reveal::Open` also orders in, marks shown/live, focuses, and schedules a redraw.
    let open_effects: Vec<_> = Reveal::Open.effects(found).into_iter().collect();
    assert!(open_effects.contains(&RevealEffect::OrderIn { focus: false }));
    assert!(open_effects.contains(&RevealEffect::Shown { live: true }));
    assert!(open_effects.contains(&RevealEffect::Focus));
    assert!(open_effects.contains(&RevealEffect::Redraw));
    assert!(!open_effects.contains(&RevealEffect::Create));

    // Once `Shown { live: true }` transitions `life.show()`, CPU frames paint and arm Rest.
    assert!(life.show());
    assert!(!linux_cpu_frame_covered(life, false, false));
    assert!(note_cpu_frame_rest(&mut rest, false, true, t0, false));
    assert_eq!(
        rest,
        Rest::Drawing {
            due: t0 + REST_AFTER,
            soft_due: t0 + SUSTAINED_TRIM_AFTER,
        }
    );
}

#[test]
fn wayland_transparent_window_opens_on_cpu_under_auto_and_gpu() {
    use super::opens_on_cpu_with_pool;
    use crate::gpu::fallback::Policy;
    use crate::window::CpuFirst;
    use rune_gpu::DeviceType::{Cpu, DiscreteGpu};

    // Wayland transparent windows open on CpuPainter under Auto/Gpu + Automatic (no live hw GPU).
    assert!(opens_on_cpu_with_pool(CpuFirst::Auto, Policy::Automatic, true, true, false, None));
    assert!(opens_on_cpu_with_pool(CpuFirst::Auto, Policy::Automatic, true, true, false, Some(Cpu)));
    assert!(opens_on_cpu_with_pool(CpuFirst::Gpu, Policy::Automatic, true, true, false, None));
    assert!(!opens_on_cpu_with_pool(CpuFirst::Auto, Policy::Automatic, true, true, false, Some(DiscreteGpu)));
    assert!(!opens_on_cpu_with_pool(CpuFirst::Auto, Policy::Automatic, true, true, true, None));

    // Pinned adapter, CpuFirst::Off, CpuFirst::Only, and X11 transparent windows stay GPU-first.
    assert!(!opens_on_cpu_with_pool(CpuFirst::Auto, Policy::Pinned, true, true, false, None));
    assert!(!opens_on_cpu_with_pool(CpuFirst::Gpu, Policy::Pinned, true, true, false, None));
    assert!(!opens_on_cpu_with_pool(CpuFirst::Off, Policy::Automatic, true, true, false, None));
    assert!(!opens_on_cpu_with_pool(CpuFirst::Only, Policy::Automatic, true, true, false, None));
    assert!(!opens_on_cpu_with_pool(CpuFirst::Auto, Policy::Automatic, false, true, false, None));

    // Opaque X11 and Wayland windows remain unchanged.
    assert!(opens_on_cpu_with_pool(CpuFirst::Auto, Policy::Automatic, false, false, false, None));
    assert!(opens_on_cpu_with_pool(CpuFirst::Auto, Policy::Automatic, true, false, false, None));
}
