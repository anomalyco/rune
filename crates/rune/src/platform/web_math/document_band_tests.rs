use crate::{Cx, El, Env, Runtime, col};

use super::*;

fn live_offscreen() -> DocumentOcclusionInput {
    // 1280x800 viewport at scrollY=0 with a 1312 px band still at translate3d(0, 1275px, 0).
    DocumentOcclusionInput {
        document: true,
        presented: true,
        doc_hidden: false,
        suspended: false,
        already_occluded: false,
        rect_top: 1275.0,
        rect_bottom: 2587.0,
        view_h: 800.0,
    }
}

fn tall_page(_: &(), _: &mut Cx<()>) -> El {
    col().w_full().h(4860.0)
}

fn short_page(_: &(), _: &mut Cx<()>) -> El {
    col().w_full().h(1000.0)
}

#[test]
fn canvas_outside_own_viewport_distinguishes_stale_band_from_overlap_and_collapse() {
    assert!(canvas_outside_own_viewport(1275.0, 2587.0, 800.0));
    assert!(canvas_outside_own_viewport(800.0, 2112.0, 800.0));
    assert!(canvas_outside_own_viewport(-1312.0, 0.0, 800.0));
    assert!(canvas_outside_own_viewport(-2000.0, -688.0, 800.0));

    // Overlapping (including an offscreen iframe whose canvas still covers its own viewport).
    assert!(!canvas_outside_own_viewport(0.0, 1312.0, 800.0));
    assert!(!canvas_outside_own_viewport(799.0, 2111.0, 800.0));
    assert!(!canvas_outside_own_viewport(-1311.0, 1.0, 800.0));

    // Collapsed or non-finite geometry.
    assert!(!canvas_outside_own_viewport(1200.0, 1200.0, 800.0));
    assert!(!canvas_outside_own_viewport(1200.0, 1100.0, 800.0));
    assert!(!canvas_outside_own_viewport(1275.0, 2587.0, 0.0));
    assert!(!canvas_outside_own_viewport(f64::NAN, 2587.0, 800.0));
    assert!(!canvas_outside_own_viewport(1275.0, f64::INFINITY, 800.0));
    assert!(!canvas_outside_own_viewport(1275.0, 2587.0, f64::NAN));
}

#[test]
fn should_probe_document_scroll_gates_on_live_visible_document() {
    let base = live_offscreen();
    assert!(should_probe_document_scroll(base));
    assert!(!should_probe_document_scroll(DocumentOcclusionInput { document: false, ..base }));
    assert!(!should_probe_document_scroll(DocumentOcclusionInput { presented: false, ..base }));
    assert!(!should_probe_document_scroll(DocumentOcclusionInput { doc_hidden: true, ..base }));
    assert!(!should_probe_document_scroll(DocumentOcclusionInput { suspended: true, ..base }));
    assert!(!should_probe_document_scroll(DocumentOcclusionInput { already_occluded: true, ..base }));
    assert!(!should_probe_document_scroll(DocumentOcclusionInput { rect_top: 0.0, rect_bottom: 1312.0, ..base }));
}

#[test]
fn same_frame_scroll_jump_defers_occlusion_and_moves_band_back_into_view() {
    // Replays the #13492 sequence: 1280x800 window, 1312 px band, scroll 1531 -> frame places
    // canvas at 1275 while window.scrollTo(0, 0) already jumped scrollY before the scroll event.
    let mut rt = Runtime::new((), tall_page, (1280.0, 1312.0), Env::default());
    rt.page_mode();
    let _ = rt.set_band(1312.0, 800.0);
    rt.frame(0.0);

    assert!(rt.set_page_scroll(1531.0));
    assert_eq!(rt.page_offset(), 1275.0);
    let applied_band = Some(rt.page_offset());

    // IntersectionObserver fires isIntersecting=false while scrollY is already 0.
    assert!(should_probe_document_scroll(live_offscreen()));
    let moved = rt.set_page_scroll(0.0);
    assert!(moved);
    assert_eq!(rt.page_offset(), 0.0);
    assert!(should_defer_document_occlusion(moved, applied_band, rt.page_offset()));

    // Even if the scroll(0) event ran just before the queued Occluded(true) callback, the
    // unapplied DOM band (1275 != 0) still defers occlusion until the catch-up frame runs.
    let moved_again = rt.set_page_scroll(0.0);
    assert!(!moved_again);
    assert!(should_defer_document_occlusion(moved_again, applied_band, rt.page_offset()));

    // Once sync_band places the canvas at 0, a later occlusion at the matching offset is honored.
    assert!(!should_defer_document_occlusion(false, Some(0.0), rt.page_offset()));
}

#[test]
fn scroll_past_clamped_document_end_still_honors_occlusion() {
    let mut rt = Runtime::new((), short_page, (1280.0, 1312.0), Env::default());
    rt.page_mode();
    let _ = rt.set_band(1312.0, 800.0);
    rt.frame(0.0);
    let applied_band = Some(rt.page_offset());
    assert_eq!(applied_band, Some(0.0));

    // Host page scrolled past the 1000 px Rune document (e.g. sibling DOM below it): band stays 0.
    let moved = rt.set_page_scroll(2000.0);
    assert!(!moved);
    assert!(!should_defer_document_occlusion(moved, applied_band, rt.page_offset()));
}

#[test]
fn occluded_document_syncs_band_only_when_offset_diverges() {
    assert!(should_sync_occluded_band(true, true, true, Some(1275.0), 0.0));
    assert!(should_sync_occluded_band(true, true, true, None, 0.0));
    assert!(!should_sync_occluded_band(true, true, true, Some(0.0), 0.0));
    assert!(!should_sync_occluded_band(true, true, false, Some(1275.0), 0.0));
    assert!(!should_sync_occluded_band(true, false, true, Some(1275.0), 0.0));
    assert!(!should_sync_occluded_band(false, true, true, Some(1275.0), 0.0));
}
