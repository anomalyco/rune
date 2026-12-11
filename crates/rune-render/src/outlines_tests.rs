//! Unit tests for Windfoil outline resize/shrink predicates and steady-state dirty detection
//! (`outline_resize_needed`, `outline_store_needs_upload`).

#![forbid(unsafe_code)]

use rune_core::shape::{DiagramPathSpec, DiagramPathTransform, PathBudget};
use rune_text::OutlineBacking;
use rune_text::outline::{DiagramPathResolution, OutlineStore, Support, WIDTH};

use super::{MIN_ROWS, outline_resize_needed, outline_store_needs_upload};

#[test]
fn outline_resize_needed_preserves_apple_vs_gpu_backing_shrink_semantics() {
    let max_rows = 4096;
    // Grow needed whenever `rows > cur_rows` on all backends.
    assert!(outline_resize_needed(
        MIN_ROWS,
        MIN_ROWS + 1,
        max_rows,
        true,
        true
    ));
    assert!(outline_resize_needed(
        MIN_ROWS,
        MIN_ROWS + 1,
        max_rows,
        true,
        false
    ));
    assert!(outline_resize_needed(
        MIN_ROWS,
        MIN_ROWS + 1,
        max_rows,
        false,
        true
    ));

    // Steady height at or above `rows`: no resize on either backend.
    assert!(!outline_resize_needed(
        MIN_ROWS, MIN_ROWS, max_rows, true, true
    ));
    assert!(!outline_resize_needed(
        MIN_ROWS, MIN_ROWS, max_rows, true, false
    ));
    assert!(!outline_resize_needed(MIN_ROWS, 1, max_rows, false, true));

    // Emptied store (`rows == 0 && cur_rows > min_rows`) shrinks immediately on all backends.
    assert!(outline_resize_needed(
        MIN_ROWS * 2,
        0,
        max_rows,
        false,
        true
    ));
    assert!(outline_resize_needed(
        MIN_ROWS * 2,
        0,
        max_rows,
        true,
        false
    ));
    assert!(!outline_resize_needed(MIN_ROWS, 0, max_rows, false, true));

    // Non-empty 4x hysteresis shrink (`cur_rows >= target_rows * 4`):
    // - Apple CPU-backed (`gpu_outline_backing == false`, `has_full_cpu_texels == true`): shrinks.
    // - Non-Apple GPU-backed (`gpu_outline_backing == true`): defers to idle `shrink_idle_outlines`.
    let big_rows = MIN_ROWS * 4;
    assert!(outline_resize_needed(big_rows, 1, max_rows, true, false));
    assert!(!outline_resize_needed(big_rows, 1, max_rows, false, false));
    assert!(!outline_resize_needed(big_rows, 1, max_rows, true, true));
    assert!(!outline_resize_needed(big_rows, 1, max_rows, false, true));

    // Oversized store past device `max_rows` clears dirty without resizing.
    assert!(!outline_resize_needed(
        max_rows,
        max_rows + 1,
        max_rows,
        true,
        true
    ));
    assert!(!outline_resize_needed(
        max_rows,
        max_rows + 1,
        max_rows,
        true,
        false
    ));
}

#[test]
fn sticky_outline_store_is_steady_noop_after_gpu_drain() {
    let max_rows = 4096;
    let cur_rows = MIN_ROWS;

    // 1. Populated store (`has_records() == true`) with pending texels needs upload.
    let mut store = OutlineStore::from_texels(vec![[1u32; 4]; WIDTH as usize + 8]);
    assert!(store.has_records());
    assert!(store.has_dirty_texels());
    assert!(outline_store_needs_upload(
        &store, cur_rows, max_rows, true, false
    ));

    // 2. Drain dirty rects and transition to `OutlineBacking::Gpu` (Windows / Linux / Android / Web
    //    steady state): `has_records()` remains `true` forever, yet `outline_store_needs_upload`
    //    is `false` in O(1) so steady frames skip `FrameStage::GlyphAtlas`.
    let mut drained = 0usize;
    store.drain_dirty_rects(|_, _, _, _, bytes| drained += bytes.len());
    assert!(drained > 0);
    assert!(!store.set_backing(OutlineBacking::Gpu));
    assert!(store.has_records());
    assert!(!store.has_dirty_texels());
    assert_eq!(store.used_len(), store.gpu_uploaded_texels());
    assert_eq!(store.cpu_texel_bytes(), 0);
    assert!(!outline_store_needs_upload(
        &store, cur_rows, max_rows, true, false
    ));

    // 3. Growth past `cur_rows` still triggers upload immediately even in GPU backing.
    assert!(outline_store_needs_upload(&store, 1, max_rows, true, false));

    // 4. `invalidate()` in GPU backing clears records (`rows == 0`): triggers shrink if oversized,
    //    or stays clean at `MIN_ROWS`.
    assert!(store.invalidate());
    assert!(!store.has_records());
    assert_eq!(store.rows(), 0);
    assert!(!outline_store_needs_upload(
        &store, MIN_ROWS, max_rows, true, false
    ));
    assert!(outline_store_needs_upload(
        &store,
        MIN_ROWS * 2,
        max_rows,
        true,
        false
    ));

    // 5. Apple CPU-backed steady state: clean after drain; `staging_lost` or 4x shrink triggers
    //    upload.
    let mut cpu_store = OutlineStore::from_texels(vec![[2u32; 4]; WIDTH as usize + 4]);
    cpu_store.drain_dirty_rects(|_, _, _, _, _| {});
    assert!(!cpu_store.has_dirty_texels());
    assert!(!outline_store_needs_upload(
        &cpu_store, MIN_ROWS, max_rows, false, false
    ));
    assert!(outline_store_needs_upload(
        &cpu_store, MIN_ROWS, max_rows, false, true
    ));
    assert!(outline_store_needs_upload(
        &cpu_store,
        MIN_ROWS * 4,
        max_rows,
        false,
        false
    ));
}

#[test]
fn cpu_backed_same_row_texel_append_triggers_outline_upload() {
    let max_rows = 4096;
    let budget = PathBudget::DEFAULT;
    let mut store = OutlineStore::default();
    store.set_support(Support::Drawn);
    assert_eq!(store.backing(), OutlineBacking::Cpu);

    // First small polygon populates row 0 (< 1024 texels).
    let poly_a = DiagramPathSpec::polygon(&[[0.0, -10.0], [10.0, 0.0], [0.0, 10.0]]);
    let res_a = store.resolve_diagram_path(
        &poly_a,
        DiagramPathTransform::Uniform2D { scale: 1.0 },
        &budget,
    );
    assert!(matches!(res_a, DiagramPathResolution::Analytic(_)));
    assert_eq!(store.rows(), 1);
    assert!(store.has_dirty_texels());
    assert!(outline_store_needs_upload(
        &store, MIN_ROWS, max_rows, false, false
    ));

    // Drain dirty rects: steady frame is clean.
    store.drain_dirty_rects(|_, _, _, _, _| {});
    assert!(!store.has_dirty_texels());
    assert!(!outline_store_needs_upload(
        &store, MIN_ROWS, max_rows, false, false
    ));

    // Append a second small polygon within the SAME 1024-texel row (`rows()` stays 1):
    // `outline_store_needs_upload` must still detect the dirty texels.
    let used_before = store.used_len();
    let poly_b = DiagramPathSpec::polygon(&[[0.0, -12.0], [12.0, 0.0], [0.0, 12.0]]);
    let res_b = store.resolve_diagram_path(
        &poly_b,
        DiagramPathTransform::Uniform2D { scale: 1.0 },
        &budget,
    );
    assert!(matches!(res_b, DiagramPathResolution::Analytic(_)));
    assert!(store.used_len() > used_before);
    assert!(store.used_len() < WIDTH as usize);
    assert_eq!(store.rows(), 1);
    assert!(store.has_dirty_texels());
    assert!(outline_store_needs_upload(
        &store, MIN_ROWS, max_rows, false, false
    ));

    // Draining returns to clean steady state.
    store.drain_dirty_rects(|_, _, _, _, _| {});
    assert!(!store.has_dirty_texels());
    assert!(!outline_store_needs_upload(
        &store, MIN_ROWS, max_rows, false, false
    ));
}
