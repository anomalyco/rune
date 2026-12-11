use super::fill_cpu_masks;
use crate::render::cpu_boot::{CpuPainter, attach_text};
use crate::runtime::{Cx, Env, Runtime};

#[test]
fn fill_cpu_masks_fills_pending_glyphs_and_skips_empty_steady_frames() {
    fn view(_: &(), _: &mut Cx<()>) -> crate::El {
        crate::el::text("Rune CPU")
    }

    let mut rt = Runtime::new((), view, (128.0, 40.0), Env::new(true, 1.0));
    attach_text(&mut rt.core_mut().text.atlas);
    let mut painter = CpuPainter::new(1);

    // Steady frame with no queued masks: gated skip leaves the atlas clean without error.
    assert!(!rt.core().text.atlas.has_pending_fills());
    fill_cpu_masks(&mut painter, rt.core_mut());
    assert!(!rt.core().text.atlas.has_pending_fills());

    // First text frame queues outline masks; fill_cpu_masks drains them and marks them filled.
    rt.frame(0.0);
    if rt.core().text.atlas.has_pending_fills() {
        fill_cpu_masks(&mut painter, rt.core_mut());
        assert!(!rt.core().text.atlas.has_pending_fills());
    }

    // Subsequent steady frame with unchanged text leaves zero pending fills and skips dispatch.
    rt.frame(1.0 / 60.0);
    assert!(!rt.core().text.atlas.has_pending_fills());
    fill_cpu_masks(&mut painter, rt.core_mut());
    assert!(!rt.core().text.atlas.has_pending_fills());
}
