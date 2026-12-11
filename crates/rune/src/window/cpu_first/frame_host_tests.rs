use super::{clear_stale_resident_caches, fill_cpu_masks};
use crate::render::cpu_boot::{CpuPainter, attach_text};
use crate::runtime::{Cx, Env, Runtime};

#[test]
fn fill_cpu_masks_fills_pending_glyphs_and_skips_empty_steady_frames() {
    fn view(_: &(), _: &mut Cx<()>) -> crate::El {
        crate::el::text("Rune CPU")
    }

    let mut rt = Runtime::new((), view, (128.0, 40.0), Env::new(true, 1.0));
    rt.set_font_smoothing(crate::FontSmoothing::WindfoilChromium);
    attach_text(&mut rt.core_mut().text.atlas);
    let mut painter = CpuPainter::new(1);

    // Steady frame with no queued masks: gated skip leaves the atlas clean without dirtying page 0.
    assert!(!rt.core().text.atlas.has_pending_fills());
    fill_cpu_masks(&mut painter, rt.core_mut());
    assert!(!rt.core().text.atlas.has_pending_fills());
    assert_eq!(rt.core_mut().text.atlas.take_dirty_rect(0), None);

    // First text frame queues outline masks; fill_cpu_masks drains them and marks CPU dirty rows.
    rt.frame(0.0);
    assert!(
        rt.core().text.atlas.has_pending_fills(),
        "expected queued CPU outline fills after first text frame",
    );
    fill_cpu_masks(&mut painter, rt.core_mut());
    assert!(!rt.core().text.atlas.has_pending_fills());
    assert!(
        rt.core_mut().text.atlas.take_dirty_rect(0).is_some(),
        "filling queued masks must write CPU texels and mark page 0 dirty",
    );

    // Subsequent steady frame with unchanged text leaves zero pending fills and skips dispatch.
    rt.frame(1.0 / 60.0);
    assert!(!rt.core().text.atlas.has_pending_fills());
    fill_cpu_masks(&mut painter, rt.core_mut());
    assert!(!rt.core().text.atlas.has_pending_fills());
    assert_eq!(rt.core_mut().text.atlas.take_dirty_rect(0), None);
}

#[test]
fn clear_stale_resident_caches_clears_and_invalidates_only_when_nonempty() {
    fn view(_: &(), _: &mut Cx<()>) -> crate::El {
        crate::el::el()
    }

    let mut rt = Runtime::new((), view, (64.0, 64.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(!rt.core().stale());
    assert!(rt.core().text.atlas.resident_caches.is_empty());

    // Empty resident_caches is a no-op and does not force a spurious redraw.
    clear_stale_resident_caches(rt.core_mut());
    assert!(!rt.core().stale());

    // Reopening a CPU window (such as a dropped hidden launcher) with a fresh empty CpuPainter
    // drops stale residency entries and invalidates so El::cache() subtrees never elide blank.
    rt.core_mut().text.atlas.resident_caches.insert(123, 456);
    clear_stale_resident_caches(rt.core_mut());
    assert!(rt.core().text.atlas.resident_caches.is_empty());
    assert!(rt.core().stale());
}
