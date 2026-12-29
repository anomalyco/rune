//! Glyph atlas uploads: a page sends only the rectangle that changed, and a first page whose
//! texture grows sends itself again without touching pages 1..N.
use super::*;
use crate::Icon;
use crate::text::{ATLAS_SIZE, TextSystem, outline::{OutlineStore, WIDTH}};

#[cfg(not(target_arch = "wasm32"))]
fn lock_image_budget_shared() -> std::sync::RwLockReadGuard<'static, ()> {
    crate::render::image_upload_offthread_tests::lock_gpu_image_test_shared()
}
#[cfg(target_arch = "wasm32")]
fn lock_image_budget_shared() {}

const SIZE: (u32, u32) = (64, 32);

const ICON: Icon = Icon { name: "box", view: 16.0, body: r#"<rect x="2" y="2" width="12" height="12" fill="currentColor"/>"# };

/// Text that draws from outlines, so the atlas pages are made as ones the GPU fills into and can
/// read back (`COPY_SRC`).
fn outlined(atlas: &mut crate::text::Atlas) {
    atlas.outlines = OutlineStore::from_texels(vec![[0; 4]; WIDTH as usize]);
}

/// Bytes `Staging::write_texture_rect` charges for a `w × h` R8 rect: exact when direct
/// texture writes ran (`now.direct > before.direct`), otherwise rows padded to 256 B.
fn staged_rect_bytes(w: u64, h: u64, direct: bool) -> u64 {
    let row = if direct { w } else { w.next_multiple_of(u64::from(rune_gpu::COPY_BYTES_PER_ROW_ALIGNMENT)) };
    row * h
}

/// Page `texture`'s texels, `ATLAS_SIZE` bytes a row.
#[cfg(not(target_arch = "wasm32"))]
fn read_page(device: &rune_gpu::Device, queue: &rune_gpu::Queue, texture: &rune_gpu::Texture) -> Vec<u8> {
    let rows = texture.height();
    let buffer = device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("atlas readback"),
        size: u64::from(ATLAS_SIZE) * u64::from(rows),
        usage: rune_gpu::BufferUsages::COPY_DST | rune_gpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&Default::default());
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        rune_gpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: rune_gpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(ATLAS_SIZE), rows_per_image: Some(rows) },
        },
        rune_gpu::Extent3d { width: ATLAS_SIZE, height: rows, depth_or_array_layers: 1 },
    );
    queue.submit([encoder.finish()]);
    let slice = buffer.slice(..);
    slice.map_async(rune_gpu::MapMode::Read, |_| {});
    device.poll(rune_gpu::PollType::wait_indefinitely()).expect("poll");
    let out = slice.get_mapped_range().expect("mapped").to_vec();
    buffer.unmap();
    out
}

/// The GPU page and the atlas's reconstructed alpha page hold the same texels for every placed row.
#[cfg(not(target_arch = "wasm32"))]
fn assert_page_matches(device: &rune_gpu::Device, queue: &rune_gpu::Queue, texture: &rune_gpu::Texture, atlas: &crate::text::Atlas, page: usize, what: &str) {
    let rows = atlas.page_rows(page) as usize * ATLAS_SIZE as usize;
    let gpu = read_page(device, queue, texture);
    let cpu = atlas.read_page_alpha(page);
    assert!(gpu[..rows] == cpu[..rows], "{what}: page {page}'s texels differ from its reconstructed page");
}

/// A second icon placed beside the first sends its own rectangle, not the whole row band, and
/// both icons' texels reach the page.
#[test]
fn a_small_icon_update_uploads_only_its_rectangle() {
    let _image_lock = lock_image_budget_shared();
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let mut text = TextSystem::default();
    outlined(&mut text.atlas);
    text.begin_frame();
    assert!(text.icon_quad(&ICON, 100, [0.0, 0.0]).is_some());
    renderer.prepare(device, queue, &mut text.atlas, &[], SIZE);
    let before = renderer.uploads.stats();

    text.begin_frame();
    assert!(text.icon_quad(&ICON, 98, [0.0, 0.0]).is_some());
    renderer.prepare(device, queue, &mut text.atlas, &[], SIZE);
    let now = renderer.uploads.stats();
    let rows = text.atlas.page_rows(0);
    let uploaded = now.bytes - before.bytes;
    let full_rows = u64::from(rows) * u64::from(ATLAS_SIZE);
    assert!(uploaded > 0, "the second icon went up");
    assert!(uploaded < full_rows, "a localized icon sends {uploaded} bytes, not {rows} full rows ({full_rows})");

    renderer.submit_uploads();
    #[cfg(not(target_arch = "wasm32"))]
    if gpu.backend() != rune_gpu::Backend::Noop {
        assert_page_matches(device, queue, &renderer.atlas, &text.atlas, 0, "two icons");
    }
}

/// The first page grows while the second holds a tall icon: only page 0's rows go up again, page
/// 0's icon comes back with them, and page 1's texels are the ones it uploaded before.
#[test]
fn a_page_zero_growth_resends_that_page_only() {
    let _image_lock = lock_image_budget_shared();
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let mut text = TextSystem::default();
    outlined(&mut text.atlas);
    // Page 0 takes a 1000px icon; taller icons fill the remaining steady pages (1..steady).
    let steady = text.atlas.steady_pages();
    text.begin_frame();
    assert!(text.icon_quad(&ICON, 1000, [0.0, 0.0]).is_some());
    for p in 1..steady {
        assert!(text.icon_quad(&ICON, 1040 + p as u32 * 2, [0.0, 0.0]).is_some());
    }
    assert_eq!(text.atlas.page_count(), steady, "the tall icons filled all {steady} steady pages");
    renderer.prepare(device, queue, &mut text.atlas, &[], SIZE);
    let page1_rows = text.atlas.page_rows(1);
    assert!(page1_rows > 1000, "page 1 holds its tall icon ({page1_rows} rows)");
    let before = renderer.uploads.stats();

    // One more tall icon fits no steady page, so the atlas recycles page 0 (coldest last-frame
    // page) and refills it past its 1024-row texture, while pages 1..steady keep their uploads.
    let overflow_px = 1040 + steady as u32 * 2;
    text.begin_frame();
    assert!(text.icon_quad(&ICON, overflow_px, [0.0, 0.0]).is_some());
    renderer.prepare(device, queue, &mut text.atlas, &[], SIZE);
    let now = renderer.uploads.stats();
    assert_eq!(text.atlas.page_count(), steady, "still {steady} steady pages");
    let rows = text.atlas.page_rows(0);
    assert!(rows > 1024, "page 0 grew past its 1024-row texture ({rows} rows)");
    assert_eq!(renderer.atlas.height(), 2048, "and page 0's texture grew with it");
    assert_eq!(text.atlas.backing(), crate::text::AtlasBacking::Gpu);
    assert!(text.atlas.data.is_empty() && text.atlas.pages.iter().all(|p| p.data.is_empty()), "flat CPU shadows stay dropped");
    let uploaded = now.bytes - before.bytes;
    let direct = now.direct > before.direct;
    let expected_icon_bytes = staged_rect_bytes(u64::from(overflow_px) + 4, u64::from(overflow_px) + 4, direct);
    assert_eq!(
        uploaded,
        expected_icon_bytes,
        "page 0's sparse icon only and nothing from page 1..{steady} ({page1_rows} rows would have gone up again)",
    );

    renderer.submit_uploads();
    #[cfg(not(target_arch = "wasm32"))]
    if gpu.backend() != rune_gpu::Backend::Noop {
        assert_page_matches(device, queue, &renderer.atlas, &text.atlas, 0, "page 0 after growth");
        for p in 1..steady {
            assert_page_matches(device, queue, &renderer.atlas_pages[p - 1].0, &text.atlas, p, "secondary page untouched by the growth");
        }
    }
}

/// Secondary glyph atlas pages start at `ATLAS_START_ROWS` (512 KiB) instead of allocating a full
/// `ATLAS_SIZE` (4 MiB) texture upfront, and double as their shelves fill without resending page 0.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn secondary_atlas_page_grows_lazily_without_resending_page_zero() {
    let _image_lock = lock_image_budget_shared();
    let Some(gpu) = Gpu::test_headless() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let mut text = TextSystem::default();
    outlined(&mut text.atlas);

    // Fill almost all of page 0 with a 1900px icon so a small 160px icon opens page 1 with <= 256 rows.
    text.begin_frame();
    assert!(text.icon_quad(&ICON, 1900, [0.0, 0.0]).is_some());
    assert!(text.icon_quad(&ICON, 160, [0.0, 0.0]).is_some());
    assert_eq!(text.atlas.page_count(), 2, "the 160px icon overflowed onto page 1");
    assert!(text.atlas.page_rows(1) <= ATLAS_START_ROWS, "page 1 starts within ATLAS_START_ROWS");
    renderer.prepare(device, queue, &mut text.atlas, &[], SIZE);
    assert_eq!(renderer.atlas_pages[0].0.height(), ATLAS_START_ROWS, "page 1 starts at 512 KiB, not 4 MiB");
    let before = renderer.uploads.stats();

    // Keep page 0 active this frame, then place a 300px icon so page 1 crosses 256 rows into 512.
    text.begin_frame();
    assert!(text.icon_quad(&ICON, 1900, [0.0, 0.0]).is_some());
    assert!(text.icon_quad(&ICON, 300, [0.0, 0.0]).is_some());
    assert_eq!(text.atlas.page_count(), 2, "still two pages");
    let rows1 = text.atlas.page_rows(1);
    assert!(rows1 > ATLAS_START_ROWS && rows1 <= ATLAS_START_ROWS * 2, "page 1 grew into 512-row bucket ({rows1})");
    renderer.prepare(device, queue, &mut text.atlas, &[], SIZE);
    let now = renderer.uploads.stats();
    assert_eq!(renderer.atlas_pages[0].0.height(), ATLAS_START_ROWS * 2, "page 1 doubled to 512 rows");
    let direct = now.direct > before.direct;
    let expected_page1_bytes = if renderer.core.allows_atlas_t2t_copy()
        && renderer.atlas_pages[0].0.usage().contains(rune_gpu::TextureUsages::COPY_SRC)
    {
        staged_rect_bytes(300 + 4, 300 + 4, direct)
    } else {
        staged_rect_bytes(160 + 4, 160 + 4, direct) + staged_rect_bytes(300 + 4, 300 + 4, direct)
    };
    assert_eq!(
        now.bytes - before.bytes,
        expected_page1_bytes,
        "only page 1's newly placed sparse icon uploads when COPY_SRC preserves prior rows GPU-to-GPU (page 0 untouched)",
    );

    renderer.submit_uploads();
    if gpu.backend() != rune_gpu::Backend::Noop {
        assert_page_matches(device, queue, &renderer.atlas, &text.atlas, 0, "page 0 untouched by page 1 growth");
        assert_page_matches(device, queue, &renderer.atlas_pages[0].0, &text.atlas, 1, "page 1 after lazy growth");
    }
}

/// Visible idle rest (`give_back(false)`) frees `Uploads::atlas_rect` scratch memory, and a
/// subsequent narrow upload regrows it cleanly with byte-exact GPU pixels.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn give_back_partial_frees_atlas_rect_scratch_and_recovers_on_next_upload() {
    let _image_lock = lock_image_budget_shared();
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let mut text = TextSystem::default();
    let images = ImageAtlas::default();
    outlined(&mut text.atlas);
    text.begin_frame();
    assert!(text.icon_quad(&ICON, 100, [0.0, 0.0]).is_some());
    renderer.prepare(device, queue, &mut text.atlas, &[], SIZE);

    // Narrow second icon upload populates `atlas_rect`.
    text.begin_frame();
    assert!(text.icon_quad(&ICON, 98, [0.0, 0.0]).is_some());
    renderer.prepare(device, queue, &mut text.atlas, &[], SIZE);
    assert!(renderer.uploads.atlas_rect.capacity() > 0, "narrow rectangle upload allocates scratch");

    renderer.give_back(false, &mut text.atlas.resident_caches, &images);
    assert_eq!(renderer.uploads.atlas_rect.capacity(), 0, "give_back(false) frees atlas_rect scratch");

    text.begin_frame();
    assert!(text.icon_quad(&ICON, 96, [0.0, 0.0]).is_some());
    renderer.prepare(device, queue, &mut text.atlas, &[], SIZE);
    assert!(renderer.uploads.atlas_rect.capacity() > 0, "subsequent narrow upload reuses fresh scratch");
    renderer.submit_uploads();
    if gpu.backend() != rune_gpu::Backend::Noop {
        assert_page_matches(device, queue, &renderer.atlas, &text.atlas, 0, "after give_back(false)");
    }
}

/// Hidden / covered rest (`give_back(true)`) frees `Uploads::atlas_rect` scratch memory, and a
/// subsequent narrow upload regrows it cleanly with byte-exact GPU pixels.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn give_back_all_frees_atlas_rect_scratch_and_recovers_on_next_upload() {
    let _image_lock = lock_image_budget_shared();
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let mut text = TextSystem::default();
    let images = ImageAtlas::default();
    outlined(&mut text.atlas);
    text.begin_frame();
    assert!(text.icon_quad(&ICON, 100, [0.0, 0.0]).is_some());
    renderer.prepare(device, queue, &mut text.atlas, &[], SIZE);

    // Narrow second icon upload populates `atlas_rect`.
    text.begin_frame();
    assert!(text.icon_quad(&ICON, 98, [0.0, 0.0]).is_some());
    renderer.prepare(device, queue, &mut text.atlas, &[], SIZE);
    assert!(renderer.uploads.atlas_rect.capacity() > 0, "narrow rectangle upload allocates scratch");

    renderer.give_back(true, &mut text.atlas.resident_caches, &images);
    assert_eq!(renderer.uploads.atlas_rect.capacity(), 0, "give_back(true) frees atlas_rect scratch");

    // Next narrow upload regrows scratch and lands exact texels on the GPU.
    text.begin_frame();
    assert!(text.icon_quad(&ICON, 96, [0.0, 0.0]).is_some());
    renderer.prepare(device, queue, &mut text.atlas, &[], SIZE);
    assert!(renderer.uploads.atlas_rect.capacity() > 0, "subsequent narrow upload reuses fresh scratch");
    renderer.submit_uploads();
    if gpu.backend() != rune_gpu::Backend::Noop {
        assert_page_matches(device, queue, &renderer.atlas, &text.atlas, 0, "after give_back(true)");
    }
}

/// External / legacy callers writing `atlas.data` and `atlas.dirty` directly (without
/// `mark_dirty_rect`) still upload full page width and never drop pixels.
#[test]
fn direct_dirty_mutation_uploads_full_width_pixels() {
    let _image_lock = lock_image_budget_shared();
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let mut text = TextSystem::default();
    outlined(&mut text.atlas);
    text.begin_frame();
    assert!(text.icon_quad(&ICON, 64, [0.0, 0.0]).is_some());
    renderer.prepare(device, queue, &mut text.atlas, &[], SIZE);
    let before = renderer.uploads.stats().bytes;

    // Direct mutation on clean atlas (after GPU prepare dropped flat shadow): resizing atlas.data
    // and setting atlas.dirty still widens to full page width and lands column 500 on GPU.
    assert!(text.atlas.data.is_empty(), "prepare dropped flat CPU shadow");
    text.atlas.data.resize((ATLAS_SIZE * 64) as usize, 0);
    text.atlas.data[50 * ATLAS_SIZE as usize + 500] = 231;
    text.atlas.dirty = Some((50, 51));
    renderer.prepare(device, queue, &mut text.atlas, &[], SIZE);
    let uploaded = renderer.uploads.stats().bytes - before;
    assert_eq!(uploaded, u64::from(ATLAS_SIZE), "direct dirty row uploads full width");
    renderer.submit_uploads();
    #[cfg(not(target_arch = "wasm32"))]
    if gpu.backend() != rune_gpu::Backend::Noop {
        let gpu_px = read_page(device, queue, &renderer.atlas);
        assert_eq!(gpu_px[50 * ATLAS_SIZE as usize + 500], 231, "column 500 reached GPU page");
    }
}

/// A fresh renderer's first upload of a small icon sends only its narrow rectangle, not full rows.
#[test]
fn first_upload_of_small_icon_sends_only_its_rectangle() {
    let _image_lock = lock_image_budget_shared();
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut text = TextSystem::default();
    text.begin_frame();
    assert!(text.icon_quad(&ICON, 40, [0.0, 0.0]).is_some());
    let rows = text.atlas.page_rows(0);
    let full_rows = u64::from(rows) * u64::from(ATLAS_SIZE);

    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    renderer.prepare(device, queue, &mut text.atlas, &[], SIZE);
    // Subtract globals writes (viewport + flags = 24 bytes) by checking comfortably below full_rows.
    let uploaded = renderer.uploads.stats().bytes;
    assert!(uploaded > 0, "first icon uploaded");
    assert!(
        uploaded < full_rows,
        "first upload sends narrow rect ({uploaded} bytes), not {rows} full rows ({full_rows})",
    );
}

/// `cpu_boot::fill_masks` marks each filled mask's rectangle so a GPU handover uploads only the
/// changed sub-rectangle and lands byte-exact texels for both filled masks and rasterized icons.
#[test]
fn fill_masks_tracks_dirty_rect_for_sub_rect_and_byte_exact_handover() {
    let _image_lock = lock_image_budget_shared();
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);

    // 1. Pure `fill_masks` marks a narrow dirty rectangle (not full page width).
    let mut text = TextSystem::default();
    text.set_font_smoothing(crate::FontSmoothing::WindfoilChromium);
    crate::render::cpu_boot::attach_text(&mut text.atlas);
    text.begin_frame();
    let style = crate::tok::TextStyle::new(14.0, 400.0);
    let layout = text.layout_rich("Hi", &[], style, 1.0, None);
    let mut quads = Vec::new();
    text.glyphs_for_layout(&layout, 1.0, [0.0, 0.0], true, &mut quads);
    let report = crate::render::cpu_boot::fill_masks(&mut text.atlas, 1);
    assert!(report.masks > 0, "expected CPU-filled outline masks");
    let rect = text.atlas.take_dirty_rect(0).expect("fill_masks marked dirty rect");
    assert!(
        rect.2 < ATLAS_SIZE,
        "fill_masks must track mask columns instead of full page width: {rect:?}",
    );

    // 2. Handover with BOTH a tall icon (`put_bordered`) and `fill_masks` glyphs placed beside it
    // on the same rows, handed to a Windfoil renderer warmed with an empty atlas (matching
    // `win32/handover.rs` after `warm_frame`).
    let mut hand = TextSystem::default();
    hand.set_font_smoothing(crate::FontSmoothing::WindfoilChromium);
    crate::render::cpu_boot::attach_text(&mut hand.atlas);
    hand.begin_frame();
    assert!(hand.icon_quad(&ICON, 100, [0.0, 0.0]).is_some());
    let layout = hand.layout_rich("Handover 123", &[], style, 1.0, None);
    quads.clear();
    hand.glyphs_for_layout(&layout, 1.0, [0.0, 0.0], true, &mut quads);
    let report = crate::render::cpu_boot::fill_masks(&mut hand.atlas, 1);
    assert!(report.masks > 0, "expected CPU-filled outline masks beside icon");

    // Warm a renderer with an empty outlined atlas (exactly like `warm_frame`), so it is already
    // Windfoil (`COPY_SRC` enabled) with zero glyph texels uploaded.
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let mut empty = crate::text::Atlas::new();
    outlined(&mut empty);
    renderer.prepare(device, queue, &mut empty, &[], SIZE);
    let before = renderer.uploads.stats().bytes;

    let outline_bytes = hand.atlas.outlines.used_texels().len() as u64 * 16;
    let rows = hand.atlas.page_rows(0);
    let full_rows = u64::from(rows) * u64::from(ATLAS_SIZE);

    renderer.prepare(device, queue, &mut hand.atlas, &[], SIZE);
    let uploaded = renderer.uploads.stats().bytes - before;
    let atlas_bytes = uploaded.saturating_sub(outline_bytes);
    assert!(atlas_bytes > 0, "handover uploaded glyph page texels");
    assert!(
        atlas_bytes < full_rows,
        "handover sends sub-rect ({atlas_bytes} bytes), not {rows} full rows ({full_rows})",
    );
    renderer.submit_uploads();
    #[cfg(not(target_arch = "wasm32"))]
    if gpu.backend() != rune_gpu::Backend::Noop {
        assert_page_matches(device, queue, &renderer.atlas, &hand.atlas, 0, "cpu_boot handover (icon + fill_masks)");
    }

    // 3. Handover to a brand-new `Renderer::new` (no prior `warm_frame`) with overflow onto page 1
    // (two tall icons fill page 0, then `fill_masks` writes glyphs onto page 1) also lands
    // byte-exact pixels on every page.
    let mut multi = TextSystem::default();
    multi.set_font_smoothing(crate::FontSmoothing::WindfoilChromium);
    crate::render::cpu_boot::attach_text(&mut multi.atlas);
    multi.begin_frame();
    assert!(multi.icon_quad(&ICON, 1000, [0.0, 0.0]).is_some());
    assert!(multi.icon_quad(&ICON, 1042, [0.0, 0.0]).is_some());
    assert_eq!(multi.atlas.page_count(), 2, "second tall icon opened page 1");
    let layout = multi.layout_rich("Page 1 masks", &[], style, 1.0, None);
    quads.clear();
    multi.glyphs_for_layout(&layout, 1.0, [0.0, 0.0], true, &mut quads);
    let report = crate::render::cpu_boot::fill_masks(&mut multi.atlas, 1);
    assert!(report.masks > 0, "expected CPU-filled outline masks on multi-page handover");
    let mut fresh = Renderer::new(device, OFFSCREEN_FORMAT);
    fresh.prepare(device, queue, &mut multi.atlas, &[], SIZE);
    fresh.submit_uploads();
    #[cfg(not(target_arch = "wasm32"))]
    if gpu.backend() != rune_gpu::Backend::Noop {
        assert_page_matches(device, queue, &fresh.atlas, &multi.atlas, 0, "fresh handover page 0");
        assert_page_matches(device, queue, &fresh.atlas_pages[0].0, &multi.atlas, 1, "fresh handover page 1");
    }
}

/// Explicit `Atlas::dirty` rows with no shelf placement survive Windfoil texture replacement
/// (growing the new texture to fit) and dropped-staging `resend_uploads` recovery.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn explicit_dirty_rows_survive_windfoil_promotion_and_resend_uploads() {
    let _image_lock = lock_image_budget_shared();
    let Some(gpu) = Gpu::test_headless() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let grown_h = ATLAS_PAGE0_START_ROWS * 2;
    let y0 = ATLAS_PAGE0_START_ROWS + 44;
    let y1 = y0 + 20;
    let y_mid = y0 + 10;
    let mut atlas = crate::text::Atlas::new();
    atlas.data.resize((ATLAS_SIZE * grown_h) as usize, 0);
    for y in y0 as usize..y1 as usize {
        atlas.data[y * ATLAS_SIZE as usize + 17] = 199;
    }
    outlined(&mut atlas);
    atlas.dirty = Some((y0, y1));

    // Windfoil promotion replaces the page texture and calls `atlas.invalidate()`; rows y0..y1
    // must grow the texture past ATLAS_PAGE0_START_ROWS and upload intact.
    renderer.prepare(device, queue, &mut atlas, &[], SIZE);
    assert_eq!(renderer.atlas.height(), grown_h, "replacement texture covers pending explicit rows");
    renderer.submit_uploads();
    let gpu_px = read_page(device, queue, &renderer.atlas);
    for y in y0 as usize..y1 as usize {
        assert_eq!(gpu_px[y * ATLAS_SIZE as usize + 17], 199, "row {y} survived Windfoil invalidate");
    }

    // Pending explicit rows also survive dropped-staging `resend_uploads()` -> `resend_rows()`.
    atlas.data[y_mid as usize * ATLAS_SIZE as usize + 23] = 244;
    atlas.dirty = Some((y_mid, y_mid + 1));
    renderer.resend_uploads(&mut atlas);
    assert_eq!(atlas.dirty, Some((y_mid, y_mid + 1)));
    renderer.prepare(device, queue, &mut atlas, &[], SIZE);
    renderer.submit_uploads();
    let gpu_px = read_page(device, queue, &renderer.atlas);
    assert_eq!(gpu_px[y_mid as usize * ATLAS_SIZE as usize + 23], 244, "row {y_mid} survived resend_uploads");

    // Subsequent unchanged prepare and trim_unused must NOT wipe externally populated rows even
    // though `atlas.page_rows(0) == 0` after `dirty` was drained.
    assert_eq!(atlas.page_rows(0), 0);
    renderer.prepare(device, queue, &mut atlas, &[], SIZE);
    renderer.submit_uploads();
    assert_eq!(renderer.atlas.height(), grown_h, "unchanged prepare must preserve external glyph page height");
    let gpu_px = read_page(device, queue, &renderer.atlas);
    assert_eq!(gpu_px[y_mid as usize * ATLAS_SIZE as usize + 23], 244, "row {y_mid} survived unchanged prepare");

    let images = ImageAtlas::default();
    renderer.trim_unused(&mut atlas.resident_caches, &images);
    assert_eq!(renderer.atlas.height(), grown_h, "trim_unused must preserve external glyph page height");
    let gpu_px = read_page(device, queue, &renderer.atlas);
    assert_eq!(gpu_px[y_mid as usize * ATLAS_SIZE as usize + 23], 244, "row {y_mid} survived trim_unused");
}

/// GPU `prepare` drops flat `2048 × H` CPU page shadows to 0 bytes while preserving exact GPU
/// pixels across incremental updates, page growth, and fresh-renderer `invalidate()` recovery.
#[test]
fn gpu_prepare_drops_flat_cpu_page_shadows_and_survives_invalidate() {
    let _image_lock = lock_image_budget_shared();
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let mut text = TextSystem::default();
    outlined(&mut text.atlas);

    text.begin_frame();
    assert!(text.icon_quad(&ICON, 40, [0.0, 0.0]).is_some());
    assert!(!text.atlas.data.is_empty(), "CPU backing allocated before first GPU prepare");
    renderer.prepare(device, queue, &mut text.atlas, &[], SIZE);
    assert_eq!(text.atlas.backing(), crate::text::AtlasBacking::Gpu);
    assert!(text.atlas.data.is_empty() && text.atlas.data.capacity() == 0, "flat CPU shadow dropped");
    let gpu_outline_backing = !cfg!(target_vendor = "apple")
        && !renderer.core.uses_cpu_atlas_fills()
        && renderer.core.allows_atlas_t2t_copy();
    if gpu_outline_backing {
        assert_eq!(text.atlas.outlines.backing(), crate::text::OutlineBacking::Gpu);
        assert_eq!(text.atlas.outlines.cpu_texel_bytes(), 0, "outline CPU texel shadow dropped after upload");
    }

    // Incremental icon upload in GPU mode allocates zero flat page bytes.
    text.begin_frame();
    assert!(text.icon_quad(&ICON, 32, [0.0, 0.0]).is_some());
    assert!(text.atlas.data.is_empty() && text.atlas.data.capacity() == 0);
    renderer.prepare(device, queue, &mut text.atlas, &[], SIZE);
    renderer.submit_uploads();
    #[cfg(not(target_arch = "wasm32"))]
    if gpu.backend() != rune_gpu::Backend::Noop
        && renderer.atlas.usage().contains(rune_gpu::TextureUsages::COPY_SRC)
    {
        assert_page_matches(device, queue, &renderer.atlas, &text.atlas, 0, "incremental GPU-backed upload");
    }

    // Fresh renderer + invalidate() resets GPU-dropped outlines cleanly and recovers every live
    // icon with 0 flat CPU shadow bytes.
    drop(renderer);
    text.atlas.invalidate();
    if gpu_outline_backing {
        assert!(!text.atlas.outlines.has_records(), "GPU-backed outline store resets cleanly on invalidate");
        outlined(&mut text.atlas);
    }
    let mut recovered = Renderer::new(device, OFFSCREEN_FORMAT);
    recovered.prepare(device, queue, &mut text.atlas, &[], SIZE);
    recovered.submit_uploads();
    assert!(text.atlas.data.is_empty() && text.atlas.data.capacity() == 0);
    #[cfg(not(target_arch = "wasm32"))]
    if gpu.backend() != rune_gpu::Backend::Noop
        && recovered.atlas.usage().contains(rune_gpu::TextureUsages::COPY_SRC)
    {
        assert_page_matches(device, queue, &recovered.atlas, &text.atlas, 0, "recovered after invalidate");
    }
}

/// Scale-change mask purge preserves GPU sparse backing, reclaims overflow GPU pages, and bumps
/// `atlas_content_gen` on both overflow drops and page-0-only resets even with zero new uploads.
#[test]
fn scale_purge_reclaims_overflow_gpu_pages_and_invalidates_layer_render_sig() {
    let _image_lock = lock_image_budget_shared();
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let mut text = TextSystem::default();
    outlined(&mut text.atlas);

    // Populate page 0 and overflow page 1, then migrate to GPU-backed storage via prepare.
    text.begin_frame();
    assert!(text.icon_quad(&ICON, 1000, [0.0, 0.0]).is_some());
    assert!(text.icon_quad(&ICON, 1042, [0.0, 0.0]).is_some());
    assert_eq!(text.atlas.page_count(), 2);
    renderer.prepare(device, queue, &mut text.atlas, &[], SIZE);
    assert_eq!(renderer.atlas_pages.len(), 1);
    assert_eq!(text.atlas.backing(), crate::text::AtlasBacking::Gpu);
    let gen_after_overflow = renderer.layers.atlas_content_gen;

    // Purging stale-scale masks keeps GPU backing and drops overflow GPU page textures cleanly.
    text.release_masks_keeping_backing();
    assert_eq!(text.atlas.backing(), crate::text::AtlasBacking::Gpu);
    assert_eq!(text.atlas.page_count(), 1);
    assert!(text.atlas.data.is_empty() && text.atlas.data.capacity() == 0);
    renderer.prepare(device, queue, &mut text.atlas, &[], SIZE);
    assert!(renderer.atlas_pages.is_empty(), "overflow GPU page texture reclaimed");
    assert!(renderer.layers.atlas_content_gen > gen_after_overflow);

    // Re-populate page 0 only (zero flat CPU shadow allocation), then purge again with zero new
    // uploads on the following prepare: atlas_content_gen must still bump for LayerRenderSig.
    text.begin_frame();
    assert!(text.icon_quad(&ICON, 40, [0.0, 0.0]).is_some());
    assert!(text.atlas.data.is_empty() && text.atlas.data.capacity() == 0);
    renderer.prepare(device, queue, &mut text.atlas, &[], SIZE);
    let gen_before_page0_purge = renderer.layers.atlas_content_gen;

    text.release_masks_keeping_backing();
    renderer.prepare(device, queue, &mut text.atlas, &[], SIZE);
    assert!(
        renderer.layers.atlas_content_gen > gen_before_page0_purge,
        "page-0-only reset bumps atlas_content_gen even when zero new glyphs upload",
    );
    assert_eq!(text.atlas.backing(), crate::text::AtlasBacking::Gpu);
    assert!(text.atlas.data.is_empty() && text.atlas.data.capacity() == 0);
}

/// Emptied glyph atlas pages shrink back to `ATLAS_START_ROWS` on all backends (zero `COPY_SRC`),
/// non-Apple `trim_unused` shrinks 4× oversized live pages GPU-to-GPU preserving exact texels,
/// and emptied / 4× oversized Windfoil outline textures shrink back to `MIN_ROWS`.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn emptied_and_oversized_glyph_and_outline_textures_shrink_cleanly() {
    let _image_lock = lock_image_budget_shared();
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let mut text = TextSystem::default();
    let images = ImageAtlas::default();
    outlined(&mut text.atlas);

    // 1. Emptied page 0 shrinks back to ATLAS_PAGE0_START_ROWS on all backends with zero COPY_SRC.
    text.begin_frame();
    assert!(text.icon_quad(&ICON, 1030, [0.0, 0.0]).is_some());
    renderer.prepare(device, queue, &mut text.atlas, &[], SIZE);
    assert_eq!(renderer.atlas.height(), 2048);

    text.release_masks_keeping_backing();
    assert_eq!(text.atlas.page_rows(0), 0);
    renderer.prepare(device, queue, &mut text.atlas, &[], SIZE);
    assert_eq!(
        renderer.atlas.height(),
        ATLAS_PAGE0_START_ROWS,
        "emptied page 0 must shrink back to ATLAS_PAGE0_START_ROWS",
    );

    // Placing a fresh icon after shrink lands exact texels on the rebound texture.
    text.begin_frame();
    assert!(text.icon_quad(&ICON, 48, [0.0, 0.0]).is_some());
    renderer.prepare(device, queue, &mut text.atlas, &[], SIZE);
    renderer.submit_uploads();
    if gpu.backend() != rune_gpu::Backend::Noop {
        assert_page_matches(device, queue, &renderer.atlas, &text.atlas, 0, "after emptied page 0 shrink");
    }

    // 2. 4x hysteresis shrink on trim_unused preserves live texels on secondary page 1 (which
    // floors at ATLAS_START_ROWS = 256) on both COPY_SRC and Apple Silicon Shared backends.
    text.release_masks_keeping_backing();
    text.begin_frame();
    assert!(text.icon_quad(&ICON, 1900, [0.0, 0.0]).is_some());
    assert!(text.icon_quad(&ICON, 1000, [0.0, 0.0]).is_some());
    assert_eq!(text.atlas.page_count(), 2);
    renderer.prepare(device, queue, &mut text.atlas, &[], SIZE);
    assert_eq!(renderer.atlas_pages[0].0.height(), 1024);

    text.release_masks_keeping_backing();
    text.begin_frame();
    assert!(text.icon_quad(&ICON, 1900, [0.0, 0.0]).is_some());
    let surviving = text.icon_quad(&ICON, 200, [0.0, 0.0]).expect("page-1 surviving icon");
    assert_eq!(surviving.atlas_page(), 1);
    assert_eq!(text.atlas.page_count(), 2);
    assert!(text.atlas.page_rows(1) <= ATLAS_START_ROWS);
    renderer.prepare(device, queue, &mut text.atlas, &[], SIZE);
    renderer.submit_uploads();
    if gpu.backend() != rune_gpu::Backend::Noop {
        device.poll(rune_gpu::PollType::wait_indefinitely()).expect("device poll");
    }
    assert_eq!(renderer.atlas_pages[0].0.height(), 1024, "prepare defers non-empty 4x shrink until trim/rest");

    let has_copy_src = renderer.atlas_pages[0].0.usage().contains(rune_gpu::TextureUsages::COPY_SRC);
    let can_shrink = (renderer.core.allows_atlas_t2t_copy()
        && has_copy_src
        && !cfg!(target_vendor = "apple"))
        || rune_gpu::uses_shared_textures(device);
    let before_page = (can_shrink && gpu.backend() != rune_gpu::Backend::Noop && has_copy_src)
        .then(|| read_page(device, queue, &renderer.atlas_pages[0].0));
    renderer.trim_unused(&mut text.atlas.resident_caches, &images);
    if !can_shrink {
        assert_eq!(
            renderer.atlas_pages[0].0.height(),
            1024,
            "non-COPY_SRC, non-Shared pages stay off shrink",
        );
    } else {
        assert_eq!(
            renderer.atlas_pages[0].0.height(),
            ATLAS_START_ROWS,
            "trim_unused must shrink 4x oversized idle glyph atlas page (1024 -> 256)",
        );
        if let Some(before_page) = before_page {
            // Reusing the 1024-row GPU page after `release_masks_keeping_backing` only uploads the
            // new sparse icon rect (leaving unallocated shelf columns from the prior 1000px icon
            // untouched), so check both exact row-copy preservation and the live icon's texels.
            let stride = ATLAS_SIZE as usize;
            let live_rows = text.atlas.page_rows(1) as usize;
            let after_page = read_page(device, queue, &renderer.atlas_pages[0].0);
            assert!(
                after_page[..live_rows * stride] == before_page[..live_rows * stride],
                "after 4x hysteresis shrink: page 1's copied rows differ from pre-shrink GPU page",
            );
            let cpu = text.atlas.read_page_alpha(1);
            let [ux, uy] = surviving.atlas_uv();
            let (x0, y0) = ((ux as usize).saturating_sub(1), (uy as usize).saturating_sub(1));
            let x1 = (ux as usize + surviving.rect[2].round() as usize + 1).min(stride);
            let y1 = (uy as usize + surviving.rect[3].round() as usize + 1).min(live_rows);
            let mut lit = false;
            for y in y0..y1 {
                let row = y * stride;
                assert_eq!(
                    &after_page[row + x0..row + x1],
                    &cpu[row + x0..row + x1],
                    "after 4x hysteresis shrink: surviving icon row {y} differs from CPU atlas",
                );
                lit |= after_page[row + x0..row + x1].iter().any(|&a| a > 0);
            }
            assert!(lit, "after 4x hysteresis shrink: surviving icon must have lit texels");
        }
    }

    // 2b. Apple Silicon MTLStorageMode::Shared (no COPY_SRC): in-flight pages stay unshrunk at
    // 1024 rows while idle pages shrink 1024 -> 256 via zero-blit row copy preserving live glyphs.
    if rune_gpu::uses_shared_textures(device) {
        let mut shared_renderer = Renderer::new(device, OFFSCREEN_FORMAT);
        let mut shared_text = TextSystem::default();
        shared_text.begin_frame();
        assert!(shared_text.icon_quad(&ICON, 1900, [0.0, 0.0]).is_some());
        assert!(shared_text.icon_quad(&ICON, 1000, [0.0, 0.0]).is_some());
        shared_renderer.prepare(device, queue, &mut shared_text.atlas, &[], (256, 256));
        assert_eq!(shared_renderer.atlas_pages[0].0.height(), 1024);
        assert!(
            !shared_renderer.atlas_pages[0].0.usage().contains(rune_gpu::TextureUsages::COPY_SRC),
            "non-Windfoil Apple Shared glyph page must stay off COPY_SRC",
        );

        shared_text.release_masks_keeping_backing();
        shared_text.begin_frame();
        assert!(shared_text.icon_quad(&ICON, 1900, [0.0, 0.0]).is_some());
        let q = shared_text.icon_quad(&ICON, 200, [0.0, 0.0]).expect("page-1 surviving icon");
        assert_eq!(q.atlas_page(), 1);
        let [ux, uy] = q.atlas_uv();
        let glyph_inst = Instance {
            rect: q.rect,
            radii: [q.lcd as u8 as f32, 0.0, 0.0, 0.0],
            fill: [1.0, 1.0, 1.0, 1.0],
            border: [0.0; 4],
            params: [0.0, KIND_GLYPH, 1.0, 1.0],
            uv: [ux, uy, 0.0, 0.0],
            clip: NO_CLIP,
            fade: [0; 4],
        };
        shared_renderer.prepare(device, queue, &mut shared_text.atlas, &[glyph_inst], (256, 256));
        shared_renderer.submit_uploads();
        device.poll(rune_gpu::PollType::wait_indefinitely()).expect("device poll");

        // Hold an unsubmitted draw referencing page 1 so is_shared_texture_idle is false.
        let target = Offscreen::new(device, 256, 256);
        let mut inflight = device.create_command_encoder(&Default::default());
        shared_renderer.draw(&mut inflight, &target.view, [0.0, 0.0, 0.0, 1.0]);
        assert!(
            !rune_gpu::is_shared_texture_idle(&shared_renderer.atlas_pages[0].0),
            "recorded draw must mark Shared glyph page in-flight",
        );
        shared_renderer.trim_unused(&mut shared_text.atlas.resident_caches, &images);
        assert_eq!(
            shared_renderer.atlas_pages[0].0.height(),
            1024,
            "in-flight Apple Shared glyph page must stay unshrunk",
        );

        // Finish the draw, read baseline pixels, wait for idle, then shrink 1024 -> 256.
        target.copy(&mut inflight);
        shared_renderer.submit(queue, inflight);
        let before_px = target.read(device);
        device.poll(rune_gpu::PollType::wait_indefinitely()).expect("device poll");
        assert!(rune_gpu::is_shared_texture_idle(&shared_renderer.atlas_pages[0].0));

        shared_renderer.trim_unused(&mut shared_text.atlas.resident_caches, &images);
        assert_eq!(
            shared_renderer.atlas_pages[0].0.height(),
            ATLAS_START_ROWS,
            "idle Apple Shared glyph page must shrink 1024 -> 256 with zero blits",
        );
        assert!(!shared_renderer.atlas_pages[0].0.usage().contains(rune_gpu::TextureUsages::COPY_SRC));

        // Redrawing the surviving page-1 icon after zero-blit shrink must match pre-shrink pixels.
        shared_renderer.prepare(device, queue, &mut shared_text.atlas, &[glyph_inst], (256, 256));
        let mut after_enc = device.create_command_encoder(&Default::default());
        shared_renderer.draw(&mut after_enc, &target.view, [0.0, 0.0, 0.0, 1.0]);
        target.copy(&mut after_enc);
        shared_renderer.submit(queue, after_enc);
        let after_px = target.read(device);
        assert!(before_px.chunks_exact(4).any(|p| p[0] > 0 || p[1] > 0 || p[2] > 0), "surviving page-1 icon must draw lit pixels");
        assert_eq!(after_px, before_px, "zero-blit Apple Shared shrink must preserve live glyph pixels");
    }

    // 3. Windfoil outline texture keeps Apple off COPY_SRC and shrinks when emptied or <= height/4.
    let min_rows = crate::render::outlines::MIN_ROWS;
    text.atlas.outlines = OutlineStore::from_texels(vec![[1, 2, 3, 4]; (WIDTH * 64) as usize]);
    renderer.prepare(device, queue, &mut text.atlas, &[], SIZE);
    let outline_tex = renderer.uber.outlines().expect("Windfoil outline texture");
    assert_eq!(outline_tex.height(), 64);
    assert_eq!(
        outline_tex.usage().contains(rune_gpu::TextureUsages::COPY_SRC),
        !cfg!(target_vendor = "apple"),
        "outline_texture must keep COPY_SRC off on Apple Silicon",
    );

    text.release_masks_keeping_backing();
    assert_eq!(text.atlas.outlines.rows(), 0);
    renderer.prepare(device, queue, &mut text.atlas, &[], SIZE);
    assert_eq!(
        renderer.uber.outlines().expect("Windfoil outline texture").height(),
        min_rows,
        "emptied OutlineStore must shrink GPU outline texture back to MIN_ROWS",
    );

    // 4x hysteresis shrink on OutlineStore (64 -> MIN_ROWS = 4 rows) through give_back / prepare.
    text.atlas.outlines = OutlineStore::from_texels(vec![[1, 2, 3, 4]; (WIDTH * 64) as usize]);
    renderer.prepare(device, queue, &mut text.atlas, &[], SIZE);
    renderer.submit_uploads();
    assert_eq!(renderer.uber.outlines().expect("Windfoil outline texture").height(), 64);
    text.atlas.outlines = OutlineStore::from_texels(vec![[5, 6, 7, 8]; (WIDTH * 4) as usize]);
    renderer.prepare(device, queue, &mut text.atlas, &[], SIZE);
    renderer.submit_uploads();
    renderer.give_back(false, &mut text.atlas.resident_caches, &images);
    let shrunk_outlines = renderer.uber.outlines().expect("Windfoil outline texture");
    assert_eq!(
        shrunk_outlines.height(),
        min_rows,
        "4x oversized OutlineStore must shrink GPU outline texture back to MIN_ROWS",
    );
    if shrunk_outlines.usage().contains(rune_gpu::TextureUsages::COPY_SRC)
        && gpu.backend() != rune_gpu::Backend::Noop
    {
        let read_rows = 4u32;
        let bytes_per_row = WIDTH * 16;
        let buf = device.create_buffer(&rune_gpu::BufferDescriptor {
            label: Some("outline readback"),
            size: u64::from(bytes_per_row) * u64::from(read_rows),
            usage: rune_gpu::BufferUsages::COPY_DST | rune_gpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            shrunk_outlines.as_image_copy(),
            rune_gpu::TexelCopyBufferInfo {
                buffer: &buf,
                layout: rune_gpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(bytes_per_row),
                    rows_per_image: Some(read_rows),
                },
            },
            rune_gpu::Extent3d { width: WIDTH, height: read_rows, depth_or_array_layers: 1 },
        );
        queue.submit([encoder.finish()]);
        let slice = buf.slice(..);
        slice.map_async(rune_gpu::MapMode::Read, |_| {});
        device.poll(rune_gpu::PollType::wait_indefinitely()).expect("outline readback poll");
        let mapped = slice.get_mapped_range().expect("mapped outline readback");
        let expected = [5u32.to_ne_bytes(), 6u32.to_ne_bytes(), 7u32.to_ne_bytes(), 8u32.to_ne_bytes()].concat();
        assert!(
            mapped.chunks_exact(16).all(|texel| texel == expected.as_slice()),
            "4x shrunk OutlineStore GPU texture must preserve all live outline texels",
        );
        drop(mapped);
        buf.unmap();
    }
}

/// Growing a non-Apple GPU-backed glyph atlas page holding promoted `Residency::GpuMask` entries
/// copies existing rows GPU-to-GPU via `COPY_SRC`, preserving promoted texels without eviction.
#[cfg(all(not(target_arch = "wasm32"), not(target_vendor = "apple")))]
#[test]
fn gpu_mask_page_growth_preserves_promoted_texels_via_copy_src() {
    let _image_lock = lock_image_budget_shared();
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let mut text = TextSystem::default();
    text.set_font_smoothing(crate::text::FontSmoothing::WindfoilChromium);
    text.atlas.outlines = OutlineStore::from_texels(vec![[0; 4]; (WIDTH * 5) as usize]);
    renderer.prepare(device, queue, &mut text.atlas, &[], SIZE);
    renderer.submit_uploads();
    assert_eq!(text.atlas.outlines.support(), crate::text::outline::Support::Drawn);

    // Emit Windfoil glyphs on top of the 5-row outline prefix so rows() > MIN_ROWS (4) on every
    // platform font while staying well inside page 0's initial ATLAS_START_ROWS (256 rows).
    let sample = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789!@#$%^&*()";
    let l16 = text.layout_rich(sample, &[], crate::TextStyle::new(16.0, 400.0), 1.0, None);
    let l20 = text.layout_rich(sample, &[], crate::TextStyle::new(20.0, 400.0), 1.0, None);
    let mut quads = Vec::new();
    text.begin_frame();
    text.glyphs_for_layout(&l16, 1.0, [0.0, 0.0], true, &mut quads);
    text.glyphs_for_layout(&l20, 1.0, [0.0, 40.0], true, &mut quads);
    assert!(!quads.is_empty());
    assert!(text.atlas.outlines.rows() > crate::render::outlines::MIN_ROWS);
    assert!(text.atlas.page_rows(0) <= ATLAS_PAGE0_START_ROWS);

    renderer.prepare(device, queue, &mut text.atlas, &[], SIZE);
    renderer.submit_uploads();
    assert_eq!(renderer.atlas.height(), ATLAS_PAGE0_START_ROWS);
    assert_eq!(text.atlas.backing(), crate::text::AtlasBacking::Gpu);
    let retains_cpu_outlines =
        renderer.core.uses_cpu_atlas_fills() || !renderer.core.allows_atlas_t2t_copy();
    if retains_cpu_outlines {
        assert_eq!(text.atlas.outlines.backing(), crate::text::OutlineBacking::Cpu);
    } else {
        assert_eq!(text.atlas.outlines.backing(), crate::text::OutlineBacking::Gpu);
    }
    let before_px = (gpu.backend() != rune_gpu::Backend::Noop
        && renderer.atlas.usage().contains(rune_gpu::TextureUsages::COPY_SRC))
    .then(|| read_page(device, queue, &renderer.atlas));

    // Rest promotes Filled -> GpuMask and shrinks outlines back to MIN_ROWS on T2T-capable GPU-fill
    // adapters; CPU-filled and non-T2T-copy adapters retain CPU outlines instead.
    let images = ImageAtlas::default();
    text.rest();
    renderer.core.sync_outline_used_rows(text.atlas.outlines.rows());
    renderer.give_back(false, &mut text.atlas.resident_caches, &images);
    if !retains_cpu_outlines {
        assert_eq!(text.atlas.outlines.rows(), 0);
        assert_eq!(
            renderer.uber.outlines().expect("Windfoil outline texture").height(),
            crate::render::outlines::MIN_ROWS,
        );
        assert!(text.atlas.has_gpu_masks_on_page(0));
    } else {
        assert!(!text.atlas.has_gpu_masks_on_page(0));
    }

    // Grow page 0 past ATLAS_PAGE0_START_ROWS without evicting settled Windfoil masks.
    let grow_icon = if ATLAS_PAGE0_START_ROWS >= 1024 { 1030 } else { 300 };
    let clock_before = text.atlas.clock();
    text.begin_frame();
    assert!(text.icon_quad(&ICON, grow_icon, [0.0, 0.0]).is_some());
    assert!(text.atlas.page_rows(0) > ATLAS_PAGE0_START_ROWS);
    renderer.prepare(device, queue, &mut text.atlas, &[], SIZE);
    renderer.submit_uploads();
    assert_eq!(renderer.atlas.height(), ATLAS_PAGE0_START_ROWS * 2);
    if !retains_cpu_outlines {
        assert!(text.atlas.has_gpu_masks_on_page(0), "copy_gpu growth must keep promoted GpuMasks");
    }
    assert_eq!(text.atlas.clock(), clock_before, "copy_gpu growth must not evict promoted GpuMasks");

    if let Some(before) = before_px {
        let after = read_page(device, queue, &renderer.atlas);
        let mut non_zero = false;
        for q in &quads {
            if q.color != 0 || q.outline.is_some() || q.atlas_page() != 0 {
                continue;
            }
            let [uxf, uyf] = q.atlas_uv();
            let (ux, uy) = (uxf as usize, uyf as usize);
            let (w, h) = (q.rect[2].round() as usize, q.rect[3].round() as usize);
            for row in 0..h {
                let off = (uy + row) * ATLAS_SIZE as usize + ux;
                let prev_row = &before[off..off + w];
                let next_row = &after[off..off + w];
                assert_eq!(next_row, prev_row, "promoted GpuMask texels must survive page growth");
                non_zero |= next_row.iter().any(|&b| b > 0);
            }
        }
        assert!(non_zero, "expected non-empty Windfoil glyph coverage in promoted page 0");
    }
}
