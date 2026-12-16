//! GPU-to-GPU glyph atlas row copy on growth for non-outlined sparse atlases and multi-renderer
//! per-page revision isolation.

use super::*;
use crate::Icon;
use crate::text::{ATLAS_SIZE, TextSystem};
#[cfg(not(target_vendor = "apple"))]
use crate::text::outline::{OutlineStore, WIDTH};

const SIZE: (u32, u32) = (64, 32);

const ICON: Icon = Icon {
    name: "box",
    view: 16.0,
    body: r#"<rect x="2" y="2" width="12" height="12" fill="currentColor"/>"#,
};

fn staged_rect_bytes(w: u64, h: u64, direct: bool) -> u64 {
    let row = if direct {
        w
    } else {
        w.next_multiple_of(u64::from(rune_gpu::COPY_BYTES_PER_ROW_ALIGNMENT))
    };
    row * h
}

/// Exact staged byte total for a full sparse resend of bordered icons `sizes` placed in order on
/// an empty page, matching `Shelf::alloc`'s shared 1 px gutter and `SPARSE_BATCH_MAX_BYTES`
/// same-shelf coalescing.
fn full_resend_bordered_bytes(sizes: &[u32], direct: bool) -> u64 {
    const MAX_BATCH: usize = 256 * 1024;
    let (mut sx, mut sy, mut sh) = (1u32, 1u32, 0u32);
    let mut rects = Vec::with_capacity(sizes.len());
    for &px in sizes {
        let slot = px + 2;
        if sx + slot + 1 > ATLAS_SIZE {
            sy += sh + 1;
            sx = 1;
            sh = 0;
        }
        let (x0, y0) = (sx - 1, sy - 1);
        rects.push((x0, y0, x0 + px + 4, y0 + px + 4));
        sx += slot + 1;
        sh = sh.max(slot);
    }
    let mut total = 0u64;
    let mut i = 0;
    while i < rects.len() {
        let mut b = rects[i];
        i += 1;
        while i < rects.len() {
            let n = rects[i];
            let area = ((b.2.max(n.2) - b.0) as usize).saturating_mul((b.3.max(n.3) - b.1) as usize);
            if n.1 != b.1 || n.0 > b.2 || area > MAX_BATCH {
                break;
            }
            b.2 = b.2.max(n.2);
            b.3 = b.3.max(n.3);
            i += 1;
        }
        total += staged_rect_bytes(u64::from(b.2 - b.0), u64::from(b.3 - b.1), direct);
    }
    total
}

fn read_page(device: &rune_gpu::Device, queue: &rune_gpu::Queue, texture: &rune_gpu::Texture) -> Vec<u8> {
    let rows = texture.height();
    let buffer = device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("atlas growth readback"),
        size: u64::from(ATLAS_SIZE) * u64::from(rows),
        usage: rune_gpu::BufferUsages::COPY_DST | rune_gpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&Default::default());
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        rune_gpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: rune_gpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(ATLAS_SIZE),
                rows_per_image: Some(rows),
            },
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

fn assert_page_matches(
    device: &rune_gpu::Device,
    queue: &rune_gpu::Queue,
    texture: &rune_gpu::Texture,
    atlas: &crate::text::Atlas,
    page: usize,
    what: &str,
) {
    let rows = atlas.page_rows(page) as usize * ATLAS_SIZE as usize;
    let gpu = read_page(device, queue, texture);
    let cpu = atlas.read_page_alpha(page);
    assert!(gpu[..rows] == cpu[..rows], "{what}: page {page}'s texels differ from reconstructed page");
}

/// Non-outlined GPU-backed sparse atlas pages (ClearType / DirectWrite / grayscale masks with
/// zero `Residency::GpuMask` entries) preserve already-uploaded rows via GPU-to-GPU
/// `copy_texture_rows` on growth when `COPY_SRC` is enabled, uploading only the newly placed
/// mask; on non-`COPY_SRC` backends (e.g. macOS Classic `MTLStorageMode::Shared`) growth falls
/// back cleanly to a full sparse resend without attempting `COPY_SRC` readback.
#[test]
fn sparse_atlas_page_zero_growth_copies_gpu_rows_without_resending_prior_masks() {
    let _image_lock = crate::render::image_upload_offthread_tests::lock_gpu_image_test_shared();
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    renderer.attach_gpu(&gpu);
    let mut text = TextSystem::default();

    let grow_icon = if ATLAS_PAGE0_START_ROWS >= 1024 { 1030 } else { 300 };
    text.begin_frame();
    assert!(text.icon_quad(&ICON, 96, [0.0, 0.0]).is_some());
    assert!(text.icon_quad(&ICON, 84, [0.0, 0.0]).is_some());
    assert!(text.atlas.page_rows(0) <= ATLAS_PAGE0_START_ROWS);
    assert!(!text.atlas.has_gpu_masks_on_page(0));
    renderer.prepare(device, queue, &mut text.atlas, &[], SIZE);
    assert_eq!(renderer.atlas.height(), ATLAS_PAGE0_START_ROWS);
    assert_eq!(text.atlas.backing(), crate::text::AtlasBacking::Gpu);
    let before = renderer.uploads.stats();

    text.begin_frame();
    assert!(text.icon_quad(&ICON, grow_icon, [0.0, 0.0]).is_some());
    assert!(text.atlas.page_rows(0) > ATLAS_PAGE0_START_ROWS);
    renderer.prepare(device, queue, &mut text.atlas, &[], SIZE);
    let now = renderer.uploads.stats();
    assert_eq!(renderer.atlas.height(), ATLAS_PAGE0_START_ROWS * 2);

    let direct = now.direct > before.direct;
    let new_only = staged_rect_bytes(u64::from(grow_icon) + 4, u64::from(grow_icon) + 4, direct);
    let full_resend = full_resend_bordered_bytes(&[96, 84, grow_icon], direct);
    if renderer.core.allows_atlas_t2t_copy()
        && renderer.atlas.usage().contains(rune_gpu::TextureUsages::COPY_SRC)
    {
        assert_eq!(
            now.bytes - before.bytes,
            new_only,
            "COPY_SRC page-0 growth must preserve prior sparse masks GPU-to-GPU without re-uploading them",
        );
        renderer.submit_uploads();
        if gpu.backend() != rune_gpu::Backend::Noop {
            assert_page_matches(
                device,
                queue,
                &renderer.atlas,
                &text.atlas,
                0,
                "sparse page 0 after GPU-copied growth",
            );
        }
    } else {
        assert_eq!(
            now.bytes - before.bytes,
            full_resend,
            "non-COPY_SRC page-0 growth must resend all live sparse masks",
        );
        renderer.submit_uploads();
    }
}

/// A second renderer sharing the same `Atlas` must never treat masks already drained by renderer A
/// as resident on its own GPU texture: growing page 0 on renderer B must fall back to a full
/// sparse resend instead of copying blank rows, after which renderer B is synced and subsequent
/// growth on renderer B uses GPU-to-GPU `copy_texture_rows`.
#[test]
fn second_renderer_resends_prior_masks_on_growth_when_first_renderer_drained_them() {
    let _image_lock = crate::render::image_upload_offthread_tests::lock_gpu_image_test_shared();
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer_a = Renderer::new(device, OFFSCREEN_FORMAT);
    renderer_a.attach_gpu(&gpu);
    let mut renderer_b = Renderer::new(device, OFFSCREEN_FORMAT);
    renderer_b.attach_gpu(&gpu);
    let mut text = TextSystem::default();

    // Renderer A drains Frame 1's masks and migrates the atlas to GPU-backed sparse storage.
    text.begin_frame();
    assert!(text.icon_quad(&ICON, 96, [0.0, 0.0]).is_some());
    assert!(text.icon_quad(&ICON, 84, [0.0, 0.0]).is_some());
    renderer_a.prepare(device, queue, &mut text.atlas, &[], SIZE);
    assert_eq!(text.atlas.backing(), crate::text::AtlasBacking::Gpu);

    // Renderer B runs a quiet frame (0 pending writes); its `(epoch, rev)` must stay unsynced.
    renderer_b.prepare(device, queue, &mut text.atlas, &[], SIZE);
    let before_b = renderer_b.uploads.stats();

    // Frame 2 grows page 0 past ATLAS_PAGE0_START_ROWS on Renderer B: must full-resend all 3 live sparse masks.
    let step1_icon = if ATLAS_PAGE0_START_ROWS >= 1024 { 1900 } else { 300 };
    text.begin_frame();
    assert!(text.icon_quad(&ICON, step1_icon, [0.0, 0.0]).is_some());
    assert!(text.atlas.page_rows(0) > ATLAS_PAGE0_START_ROWS);
    renderer_b.prepare(device, queue, &mut text.atlas, &[], SIZE);
    let after_b = renderer_b.uploads.stats();
    assert_eq!(renderer_b.atlas.height(), ATLAS_PAGE0_START_ROWS * 2);

    let direct = after_b.direct > before_b.direct;
    let full_resend = full_resend_bordered_bytes(&[96, 84, step1_icon], direct);
    assert_eq!(
        after_b.bytes - before_b.bytes,
        full_resend,
        "unsynced second renderer must full-resend all live sparse masks on page growth",
    );
    renderer_b.submit_uploads();
    if gpu.backend() != rune_gpu::Backend::Noop
        && renderer_b.atlas.usage().contains(rune_gpu::TextureUsages::COPY_SRC)
    {
        assert_page_matches(
            device,
            queue,
            &renderer_b.atlas,
            &text.atlas,
            0,
            "second renderer page 0 after forced full resend",
        );
    }

    // Now Renderer B is synced: on desktop (where page 0 is now at 2048), seed overflow page 1 at
    // 256 rows and grow it 256 -> 512 GPU-to-GPU; on mobile/wasm grow page 0 512 -> 1024 GPU-to-GPU.
    if ATLAS_PAGE0_START_ROWS >= 1024 {
        text.begin_frame();
        assert!(text.icon_quad(&ICON, 160, [0.0, 0.0]).is_some());
        assert_eq!(text.atlas.page_count(), 2);
        assert!(text.atlas.page_rows(1) <= ATLAS_START_ROWS);
        renderer_b.prepare(device, queue, &mut text.atlas, &[], SIZE);
        assert_eq!(renderer_b.atlas_pages[0].0.height(), ATLAS_START_ROWS);

        let before_b2 = renderer_b.uploads.stats();
        text.begin_frame();
        assert!(text.icon_quad(&ICON, 300, [0.0, 0.0]).is_some());
        assert!(text.atlas.page_rows(1) > ATLAS_START_ROWS);
        renderer_b.prepare(device, queue, &mut text.atlas, &[], SIZE);
        let after_b2 = renderer_b.uploads.stats();
        assert_eq!(renderer_b.atlas_pages[0].0.height(), ATLAS_START_ROWS * 2);
        if renderer_b.core.allows_atlas_t2t_copy()
            && renderer_b.atlas_pages[0].0.usage().contains(rune_gpu::TextureUsages::COPY_SRC)
        {
            let direct2 = after_b2.direct > before_b2.direct;
            assert_eq!(
                after_b2.bytes - before_b2.bytes,
                staged_rect_bytes(300 + 4, 300 + 4, direct2),
                "synced second renderer must copy prior rows GPU-to-GPU on subsequent growth",
            );
        }
    } else {
        let before_b2 = renderer_b.uploads.stats();
        text.begin_frame();
        assert!(text.icon_quad(&ICON, 520, [0.0, 0.0]).is_some());
        assert!(text.atlas.page_rows(0) > ATLAS_START_ROWS * 2);
        renderer_b.prepare(device, queue, &mut text.atlas, &[], SIZE);
        let after_b2 = renderer_b.uploads.stats();
        assert_eq!(renderer_b.atlas.height(), ATLAS_START_ROWS * 4);
        if renderer_b.core.allows_atlas_t2t_copy()
            && renderer_b.atlas.usage().contains(rune_gpu::TextureUsages::COPY_SRC)
        {
            let direct2 = after_b2.direct > before_b2.direct;
            assert_eq!(
                after_b2.bytes - before_b2.bytes,
                staged_rect_bytes(520 + 4, 520 + 4, direct2),
                "synced second renderer must copy prior rows GPU-to-GPU on subsequent growth",
            );
        }
    }
    renderer_b.submit_uploads();
}

/// Promoted `Residency::GpuMask` entries resident on renderer A must never cause renderer B to
/// copy blank rows on page growth: `can_copy_grown_atlas_page` checks per-renderer `(epoch, rev)`
/// unconditionally before trusting `has_gpu_masks_on_page`.
#[cfg(not(target_vendor = "apple"))]
#[test]
fn second_renderer_does_not_copy_blank_rows_for_first_renderers_promoted_gpu_masks() {
    let _image_lock = crate::render::image_upload_offthread_tests::lock_gpu_image_test_shared();
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer_a = Renderer::try_create(device, OFFSCREEN_FORMAT, false).expect("windfoil renderer");
    renderer_a.attach_gpu(&gpu);
    if renderer_a.core.uses_cpu_atlas_fills() || !renderer_a.core.allows_atlas_t2t_copy() {
        // CPU-filled and non-T2T-copy adapters retain CPU outlines and never create GPU-only GpuMasks.
        return;
    }
    let mut renderer_b = Renderer::try_create(device, OFFSCREEN_FORMAT, false).expect("windfoil renderer");
    renderer_b.attach_gpu(&gpu);
    let mut text = TextSystem::default();
    text.set_font_smoothing(crate::text::FontSmoothing::WindfoilChromium);
    text.atlas.outlines = OutlineStore::from_texels(vec![[0; 4]; (WIDTH * 5) as usize]);

    // Warm both renderers onto Windfoil outlines on empty atlas, then populate & promote on A.
    let mut empty = crate::text::Atlas::new();
    empty.outlines = OutlineStore::from_texels(vec![[0; 4]; WIDTH as usize]);
    renderer_b.prepare(device, queue, &mut empty, &[], SIZE);
    renderer_a.prepare(device, queue, &mut text.atlas, &[], SIZE);
    renderer_a.submit_uploads();

    let layout = text.layout_rich("ABCabc123", &[], crate::TextStyle::new(16.0, 400.0), 1.0, None);
    let mut quads = Vec::new();
    text.begin_frame();
    text.glyphs_for_layout(&layout, 1.0, [0.0, 0.0], true, &mut quads);
    renderer_a.prepare(device, queue, &mut text.atlas, &[], SIZE);
    renderer_a.submit_uploads();

    text.rest();
    assert!(text.atlas.has_gpu_masks_on_page(0));
    assert_eq!(renderer_a.atlas.height(), ATLAS_PAGE0_START_ROWS);
    assert_eq!(renderer_b.atlas.height(), ATLAS_PAGE0_START_ROWS);

    // Growing page 0 on Renderer B must NOT trust Renderer A's promoted GpuMasks; it falls back
    // to `resend_page(0)`, which safely evicts unrecoverable GpuMasks instead of copying blanks.
    let grow_icon = if ATLAS_PAGE0_START_ROWS >= 1024 { 1030 } else { 300 };
    let clock_before = text.atlas.clock();
    text.begin_frame();
    assert!(text.icon_quad(&ICON, grow_icon, [0.0, 0.0]).is_some());
    assert!(text.atlas.page_rows(0) > ATLAS_PAGE0_START_ROWS);
    renderer_b.prepare(device, queue, &mut text.atlas, &[], SIZE);
    renderer_b.submit_uploads();
    assert_eq!(renderer_b.atlas.height(), ATLAS_PAGE0_START_ROWS * 2);
    assert!(
        !text.atlas.has_gpu_masks_on_page(0),
        "unsynced second renderer must not retain another renderer's unrecoverable GpuMasks across growth",
    );
    assert!(
        text.atlas.clock() > clock_before,
        "evicting unrecoverable GpuMasks on unsynced second-renderer growth must advance atlas clock",
    );
}