use super::super::raster::Spawn;
use super::{FillScratch, attach_text, fill_with, fill_with_scratch};
use crate::FontSmoothing;
use crate::text::TextSystem;
use crate::tok::TextStyle;

fn queue_text(text: &mut TextSystem, sample: &str, size: f32) {
    text.begin_frame();
    let style = TextStyle::new(size, 400.0);
    let layout = text.layout_rich(sample, &[], style, 1.0, None);
    let mut quads = Vec::new();
    text.glyphs_for_layout(&layout, 1.0, [0.0, 0.0], true, &mut quads);
}

#[test]
fn fill_scratch_reuses_buffers_matches_fresh_and_releases_on_trim_and_rest() {
    let mut text_reused = TextSystem::default();
    text_reused.set_font_smoothing(FontSmoothing::WindfoilChromium);
    attach_text(&mut text_reused.atlas);

    let mut text_fresh = TextSystem::default();
    text_fresh.set_font_smoothing(FontSmoothing::WindfoilChromium);
    attach_text(&mut text_fresh.atlas);

    let mut scratch = FillScratch::default();
    assert_eq!(scratch.retained_bytes(), 0);

    // Empty batch early-outs with zero allocations.
    let empty = fill_with_scratch(&mut text_reused.atlas, &|n| Spawn(n.min(2)), &mut scratch);
    assert_eq!(empty.masks, 0);
    assert_eq!(scratch.retained_bytes(), 0);

    // Batch 1 (burst): large set of glyphs populates FillScratch.
    let burst = "ABCDEFGHIJKLMNOPQRSTUVWXYZ abcdefghijklmnopqrstuvwxyz 0123456789 !@#$%^&*()";
    queue_text(&mut text_reused, burst, 16.0);
    queue_text(&mut text_fresh, burst, 16.0);
    let r1 = fill_with_scratch(&mut text_reused.atlas, &|n| Spawn(n.min(2)), &mut scratch);
    let f1 = fill_with(&mut text_fresh.atlas, &|n| Spawn(n.min(2)));
    assert!(r1.masks > 0);
    assert_eq!((r1.masks, r1.texels), (f1.masks, f1.texels));
    assert_eq!(
        text_reused.atlas.page_data(0),
        text_fresh.atlas.page_data(0)
    );
    let burst_bytes = scratch.retained_bytes();
    assert!(burst_bytes > 0);

    // Close burst trim window.
    scratch.trim_unused();
    assert!(scratch.retained_bytes() > 0);

    // Batch 2 (small): distinct glyphs reuse warm scratch and produce bit-exact atlas bytes.
    let small = "Hi";
    queue_text(&mut text_reused, small, 24.0);
    queue_text(&mut text_fresh, small, 24.0);
    let r2 = fill_with_scratch(&mut text_reused.atlas, &|n| Spawn(n.min(2)), &mut scratch);
    let f2 = fill_with(&mut text_fresh.atlas, &|n| Spawn(n.min(2)));
    assert!(r2.masks > 0);
    assert_eq!((r2.masks, r2.texels), (f2.masks, f2.texels));
    assert_eq!(
        text_reused.atlas.page_data(0),
        text_fresh.atlas.page_data(0)
    );

    // Active trim shrinks burst slack via 2× hysteresis while remaining warm.
    scratch.trim_unused();
    let shrunk_bytes = scratch.retained_bytes();
    assert!(
        shrunk_bytes < burst_bytes,
        "2× hysteresis must shrink burst FillScratch slack"
    );

    // Second active trim with no fills since releases all retained buffers.
    scratch.trim_unused();
    assert_eq!(scratch.retained_bytes(), 0);

    // Rest release_all drops active buffers immediately to zero bytes.
    queue_text(&mut text_reused, "Rest", 20.0);
    let r3 = fill_with_scratch(&mut text_reused.atlas, &|n| Spawn(n.min(2)), &mut scratch);
    assert!(r3.masks > 0);
    assert!(scratch.retained_bytes() > 0);
    scratch.release_all();
    assert_eq!(scratch.retained_bytes(), 0);
}

#[test]
fn group_state_resets_to_pending_on_clear_and_skips_unready_groups() {
    use super::super::raster::Exec;
    use super::GroupState;

    struct NoopExec;
    impl Exec for NoopExec {
        fn threads(&self) -> usize {
            1
        }
        fn run(&self, _job: &(dyn Fn() + Sync)) {}
    }

    let mut text = TextSystem::default();
    text.set_font_smoothing(FontSmoothing::WindfoilChromium);
    attach_text(&mut text.atlas);
    let mut scratch = FillScratch::default();

    // First fill populates `done` slots and transitions them to Ready.
    queue_text(&mut text, "Ready", 16.0);
    let r1 = fill_with_scratch(&mut text.atlas, &|_| Spawn(1), &mut scratch);
    assert!(r1.masks > 0);
    assert!(
        scratch
            .done
            .iter()
            .any(|s| s.lock().unwrap().state == GroupState::Ready)
    );

    // clear() resets every retained slot back to Pending.
    scratch.clear();
    assert!(
        scratch
            .done
            .iter()
            .all(|s| s.lock().unwrap().state == GroupState::Pending)
    );

    // If a worker fails to run/complete (leaving slots Pending), write_cpu_fill is skipped cleanly
    // without panicking on empty/truncated masks.
    queue_text(&mut text, "Skipped", 16.0);
    let _ = fill_with_scratch(&mut text.atlas, &|_| NoopExec, &mut scratch);
    assert!(
        scratch
            .done
            .iter()
            .all(|s| s.lock().unwrap().state == GroupState::Pending)
    );
}
