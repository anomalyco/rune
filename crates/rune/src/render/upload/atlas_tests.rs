//! Glyph atlas uploads: a page sends only the rectangle that changed, and a first page whose
//! texture grows sends itself again without touching pages 1..N.
use super::*;
use crate::Icon;
use crate::text::{ATLAS_SIZE, TextSystem, outline::{OutlineStore, WIDTH}};

const SIZE: (u32, u32) = (64, 32);

const ICON: Icon = Icon { name: "box", view: 16.0, body: r#"<rect x="2" y="2" width="12" height="12" fill="currentColor"/>"# };

/// Text that draws from outlines, so the atlas pages are made as ones the GPU fills into and can
/// read back (`COPY_SRC`).
fn outlined(atlas: &mut crate::text::Atlas) {
    atlas.outlines = OutlineStore::from_texels(vec![[0; 4]; WIDTH as usize]);
}

/// Page `texture`'s texels, `ATLAS_SIZE` bytes a row.
fn read_page(device: &wgpu::Device, queue: &wgpu::Queue, texture: &wgpu::Texture) -> Vec<u8> {
    let rows = texture.height();
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("atlas readback"),
        size: u64::from(ATLAS_SIZE) * u64::from(rows),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&Default::default());
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(ATLAS_SIZE), rows_per_image: Some(rows) },
        },
        wgpu::Extent3d { width: ATLAS_SIZE, height: rows, depth_or_array_layers: 1 },
    );
    queue.submit([encoder.finish()]);
    let slice = buffer.slice(..);
    slice.map_async(wgpu::MapMode::Read, |_| {});
    device.poll(wgpu::PollType::wait_indefinitely()).expect("poll");
    let out = slice.get_mapped_range().expect("mapped").to_vec();
    buffer.unmap();
    out
}

/// The GPU page and the CPU page hold the same texels for every row the shelves placed masks in.
fn assert_page_matches(device: &wgpu::Device, queue: &wgpu::Queue, texture: &wgpu::Texture, atlas: &crate::text::Atlas, page: usize, what: &str) {
    let rows = atlas.page_rows(page) as usize * ATLAS_SIZE as usize;
    let gpu = read_page(device, queue, texture);
    let cpu = atlas.page_data(page).expect("page");
    assert!(gpu[..rows] == cpu[..rows], "{what}: page {page}'s texels differ from its CPU copy");
}

/// A second icon placed beside the first sends its own rectangle, not the whole row band, and
/// both icons' texels reach the page.
#[test]
fn a_small_icon_update_uploads_only_its_rectangle() {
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
    assert_page_matches(device, queue, &renderer.atlas, &text.atlas, 0, "two icons");
}

/// A CPU painter fills the atlas from the same masks (`cpu_boot`) and marks their rows, not
/// their columns: a renderer's first upload of that atlas sends every placed row at full width,
/// so texels outside this atlas's tracked rectangles reach the new texture.
#[test]
fn a_first_upload_sends_every_placed_row_at_full_width() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut text = TextSystem::default();
    text.begin_frame();
    assert!(text.icon_quad(&ICON, 100, [0.0, 0.0]).is_some());
    // What `fill_masks` leaves: the rows of the mask it filled, outside the icon's rectangle.
    text.atlas.data[50 * ATLAS_SIZE as usize + 500] = 231;
    text.atlas.dirty = Some((0, text.atlas.page_rows(0)));
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    renderer.prepare(device, queue, &mut text.atlas, &[], SIZE);
    let rows = text.atlas.page_rows(0);
    let uploaded = renderer.uploads.stats().bytes;
    assert!(
        uploaded >= u64::from(rows) * u64::from(ATLAS_SIZE),
        "a first upload takes every placed row at full width ({rows} rows, {uploaded} bytes)",
    );
}

/// The first page grows while the second holds a tall icon: only page 0's rows go up again, page
/// 0's icon comes back with them, and page 1's texels are the ones it uploaded before.
#[test]
fn a_page_zero_growth_resends_that_page_only() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let mut text = TextSystem::default();
    outlined(&mut text.atlas);
    // Page 0 takes a 1000px icon. The taller one can't fit beside it, so page 1 takes it.
    text.begin_frame();
    assert!(text.icon_quad(&ICON, 1000, [0.0, 0.0]).is_some());
    assert!(text.icon_quad(&ICON, 1042, [0.0, 0.0]).is_some());
    assert_eq!(text.atlas.page_count(), 2, "the tall icon opened page 1");
    renderer.prepare(device, queue, &mut text.atlas, &[], SIZE);
    let page1_rows = text.atlas.page_rows(1);
    assert!(page1_rows > 1000, "page 1 holds its tall icon ({page1_rows} rows)");
    let before = renderer.uploads.stats();

    // A third tall icon fits neither page, so the atlas recycles page 0 (idle since the last
    // frame) and refills it past its 1024-row texture, while page 1 keeps everything it uploaded.
    text.begin_frame();
    assert!(text.icon_quad(&ICON, 1044, [0.0, 0.0]).is_some());
    renderer.prepare(device, queue, &mut text.atlas, &[], SIZE);
    let now = renderer.uploads.stats();
    assert_eq!(text.atlas.page_count(), 2, "still two pages");
    let rows = text.atlas.page_rows(0);
    assert!(rows > 1024, "page 0 grew past its 1024-row texture ({rows} rows)");
    assert_eq!(renderer.atlas.height(), 2048, "and page 0's texture grew with it");
    assert_eq!(
        now.bytes - before.bytes,
        u64::from(rows) * u64::from(ATLAS_SIZE),
        "page 0's rows and nothing from page 1 ({page1_rows} rows would have gone up again)",
    );

    renderer.submit_uploads();
    assert_page_matches(device, queue, &renderer.atlas, &text.atlas, 0, "page 0 after growth");
    assert_page_matches(device, queue, &renderer.atlas_pages[0].0, &text.atlas, 1, "page 1 untouched by the growth");
}
