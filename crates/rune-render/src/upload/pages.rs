//! Glyph atlas page growth, shrink, and coalesced CPU/sparse texture uploads.

use rune_staging::Staging;

use crate::{ATLAS_PAGE0_START_ROWS, ATLAS_SIZE, ATLAS_START_ROWS, Atlas, Renderer};

/// Largest rectangle gathered into rows for a glyph atlas upload before the whole dirty row band
/// goes up instead: the scratch stays under a megabyte, and a page-sized update copies no more.
pub(super) const RECT_GATHER_MAX: usize = 1 << 20;

/// Outcome of syncing glyph atlas page textures and sparse/CPU uploads for one `prepare` pass.
pub(super) struct GlyphPageSync {
    pub(super) atlas_mutated: bool,
    pub(super) atlas_overwrote: bool,
    pub(super) glyph_dropped_or_replaced: bool,
    pub(super) atlas_changed: bool,
    pub(super) existing_atlas_changed: bool,
    pub(super) pre_pages: [(u64, u64, bool); 8],
}

impl Renderer {
    /// Writes rows `y0..y1` of `texture` from its tightly packed CPU copy `data`.
    pub fn write_rows(
        staging: &Staging,
        texture: &rune_gpu::Texture,
        data: &[u8],
        (y0, y1): (u32, u32),
    ) {
        if y1 <= y0 {
            return;
        }
        let row = texture.width() * texture.format().block_copy_size(None).unwrap_or(1);
        let max_y = (data.len() / row as usize) as u32;
        let y1 = y1.min(max_y);
        if y1 <= y0 {
            return;
        }
        staging.write_texture_rows(texture, y0, &data[(y0 * row) as usize..(y1 * row) as usize]);
    }

    /// Writes rectangle `(x0, y0, x1, y1)` of `texture` from its full-width CPU copy `data`. A
    /// narrow rectangle's rows are gathered into `scratch` so only the changed texels go up;
    /// full-width rows or a rectangle past [`RECT_GATHER_MAX`] copy the rows as they are.
    pub(super) fn write_rect(
        staging: &Staging,
        texture: &rune_gpu::Texture,
        data: &[u8],
        (x0, y0, x1, y1): (u32, u32, u32, u32),
        scratch: &mut Vec<u8>,
    ) {
        let width = texture.width();
        let block = texture.format().block_copy_size(None).unwrap_or(1) as usize;
        let stride = width as usize * block;
        let (y0, y1) = (y0, y1.min((data.len() / stride) as u32));
        let (x0, x1) = (x0.min(width), x1.min(width));
        if y1 <= y0 || x1 <= x0 {
            return;
        }
        let row = (x1 - x0) as usize * block;
        let bytes = row * (y1 - y0) as usize;
        if (x0 == 0 && x1 == width) || bytes > RECT_GATHER_MAX {
            return Self::write_rows(staging, texture, data, (y0, y1));
        }
        scratch.clear();
        scratch.reserve(bytes);
        for y in y0..y1 {
            let at = y as usize * stride + x0 as usize * block;
            scratch.extend_from_slice(&data[at..at + row]);
        }
        staging.write_texture_rect(texture, x0, y0, x1 - x0, y1 - y0, scratch);
    }

    /// Uploads pending writes for glyph atlas `page` into `texture`, draining flat `page.data`
    /// when present (CPU-backed / external callers) or coalesced sparse strips in GPU-backed mode.
    /// Returns `(wrote, non_append_overwrite)` where `non_append_overwrite` is `true` whenever
    /// existing texels may have been overwritten (flat CPU / external `dirty` writes, in-place
    /// bordered icon updates, or full-page resends).
    pub(super) fn upload_atlas_page(
        staging: &Staging,
        texture: &rune_gpu::Texture,
        atlas: &mut Atlas,
        page: usize,
        force_full: bool,
        scratch: &mut Vec<u8>,
    ) -> (bool, bool) {
        let mut wrote = false;
        let overwrote = if atlas.page_data(page).is_some_and(|d| !d.is_empty()) {
            atlas.merge_sparse_into_cpu_page(page);
            if force_full {
                atlas.resend_page(page);
            }
            if let Some(rect) = atlas.take_dirty_rect(page) {
                atlas.rows_uploaded(page, (rect.1, rect.3));
                let data = atlas.page_data(page).unwrap_or(&[]);
                Self::write_rect(staging, texture, data, rect, scratch);
                wrote = true;
                true
            } else {
                false
            }
        } else {
            atlas.drain_sparse_uploads(page, force_full, scratch, |x, y, w, h, bytes| {
                wrote = true;
                staging.write_texture_rect(texture, x, y, w, h, bytes);
            })
        };
        if scratch.capacity() > RECT_GATHER_MAX {
            *scratch = Vec::new();
        }
        (wrote, overwrote)
    }

    /// Synchronizes page 0 and secondary/overflow glyph atlas GPU textures (growing via
    /// `COPY_SRC` GPU-to-GPU row copy when available, shrinking emptied pages, and uploading
    /// coalesced dirty masks).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn sync_glyph_atlas_pages(
        &mut self,
        device: &rune_gpu::Device,
        staging: &Staging,
        atlas: &mut Atlas,
        staging_lost: bool,
        retain_cpu: bool,
        allow_lcd_frame: bool,
        mut atlas_mutated: bool,
        mut glyph_dropped_or_replaced: bool,
        mut atlas_changed: bool,
    ) -> GlyphPageSync {
        let mut pre_pages = Self::snapshot_atlas_page_states(atlas);
        let mut existing_atlas_changed = atlas_changed;
        let rows = atlas.page_rows(0);
        let filled = crate::variant::windfoil_warm::atlas_needs_render_attachment(self.uber.outlines().is_some());
        if rows > self.atlas.height() {
            self.submit_fills();
            let height = rows.next_power_of_two().clamp(ATLAS_PAGE0_START_ROWS, ATLAS_SIZE);
            let grown = rune_staging::OwnedTexture::from(Self::atlas_texture(device, filled, height));
            let old = std::mem::replace(&mut self.atlas, grown);
            if self.can_copy_grown_atlas_page(atlas, 0, &old, staging_lost) {
                staging.copy_texture_rows(&old, &self.atlas, old.height());
            } else {
                atlas.resend_page(0);
                pre_pages[0].2 = true;
            }
            self.rebind_all(device);
            atlas_mutated = true;
        } else if rows == 0
            && self.uploads.external_atlas_rows(0) == 0
            && self.atlas.height() > ATLAS_PAGE0_START_ROWS
        {
            // Emptied shelf-managed page 0: shrink straight back to `ATLAS_PAGE0_START_ROWS` on all backends (zero `COPY_SRC`).
            self.submit_fills();
            self.atlas = Self::atlas_texture(device, filled, ATLAS_PAGE0_START_ROWS).into();
            self.uploads.set_atlas_page_state(0, (0, 0));
            self.rebind_all(device);
            atlas_mutated = true;
        }
        atlas.outlines.set_support(self.effective_outline_support(retain_cpu));
        let lcd_ready = self.lcd_ready(device, atlas.lcd_wanted);
        self.lcd_frame = allow_lcd_frame && lcd_ready && atlas.lcd;
        let mut atlas_overwrote = false;
        let (wrote0, overwrote0) = Self::upload_atlas_page(
            staging,
            &self.atlas,
            atlas,
            0,
            false,
            &mut self.uploads.atlas_rect,
        );
        if wrote0 && atlas.page_rows(0) < rows {
            self.uploads.note_external_atlas_rows(0, rows);
        }
        atlas_mutated |= wrote0;
        atlas_overwrote |= overwrote0;
        if self.atlas_pages.len() > atlas.pages.len() {
            self.atlas_pages.truncate(atlas.pages.len());
            self.uploads
                .atlas_external_rows
                .truncate(1 + atlas.pages.len());
            self.uploads
                .atlas_page_epochs
                .truncate(1 + atlas.pages.len());
            self.layers.truncate_glyph_versions(atlas.pages.len());
            glyph_dropped_or_replaced = true;
            atlas_changed = true;
            existing_atlas_changed = true;
        }
        for index in 0..atlas.pages.len() {
            let page_rows = atlas.page_rows(index + 1);
            let needed = page_rows
                .next_power_of_two()
                .clamp(ATLAS_START_ROWS, ATLAS_SIZE);
            let mut created = false;
            if index >= self.atlas_pages.len() {
                let texture = rune_staging::OwnedTexture::from(Self::atlas_texture(device, filled, needed));
                let bind = Self::bind_group(
                    device,
                    &self.bind_layout,
                    &self.globals,
                    self.uber.outlines(),
                    &texture,
                    &texture,
                    &self.image_sampler,
                    None,
                );
                self.atlas_pages.push((texture, bind));
                self.uploads.set_atlas_page_state(index + 1, (0, 0));
                if let Some(slot) = pre_pages.get_mut(index + 1) {
                    slot.2 = true;
                }
                self.layers.push_glyph_version();
                atlas_changed = true;
                created = true;
            } else if needed > self.atlas_pages[index].0.height() {
                self.submit_fills();
                let texture = rune_staging::OwnedTexture::from(Self::atlas_texture(device, filled, needed));
                let bind = Self::bind_group(
                    device,
                    &self.bind_layout,
                    &self.globals,
                    self.uber.outlines(),
                    &texture,
                    &texture,
                    &self.image_sampler,
                    None,
                );
                let (old, _) = std::mem::replace(&mut self.atlas_pages[index], (texture, bind));
                if self.can_copy_grown_atlas_page(atlas, index + 1, &old, staging_lost) {
                    staging.copy_texture_rows(&old, &self.atlas_pages[index].0, old.height());
                } else {
                    atlas.resend_page(index + 1);
                    if let Some(slot) = pre_pages.get_mut(index + 1) {
                        slot.2 = true;
                    }
                }
                self.layers.bump_glyph_version(index);
                atlas_changed = true;
                existing_atlas_changed = true;
                glyph_dropped_or_replaced = true;
            } else if page_rows == 0
                && self.uploads.external_atlas_rows(index + 1) == 0
                && self.atlas_pages[index].0.height() > ATLAS_START_ROWS
            {
                self.submit_fills();
                let texture = rune_staging::OwnedTexture::from(Self::atlas_texture(device, filled, ATLAS_START_ROWS));
                let bind = Self::bind_group(
                    device,
                    &self.bind_layout,
                    &self.globals,
                    self.uber.outlines(),
                    &texture,
                    &texture,
                    &self.image_sampler,
                    None,
                );
                self.atlas_pages[index] = (texture, bind);
                self.uploads.set_atlas_page_state(index + 1, (0, 0));
                self.layers.bump_glyph_version(index);
                atlas_changed = true;
                existing_atlas_changed = true;
                glyph_dropped_or_replaced = true;
            }
            let (wrote, overwrote) = Self::upload_atlas_page(
                staging,
                &self.atlas_pages[index].0,
                atlas,
                index + 1,
                created,
                &mut self.uploads.atlas_rect,
            );
            if wrote && atlas.page_rows(index + 1) < page_rows {
                self.uploads.note_external_atlas_rows(index + 1, page_rows);
            }
            atlas_mutated |= wrote;
            // Populating a newly appended overflow page leaves all existing pages untouched.
            if !created {
                atlas_overwrote |= overwrote;
            }
        }
        GlyphPageSync {
            atlas_mutated,
            atlas_overwrote,
            glyph_dropped_or_replaced,
            atlas_changed,
            existing_atlas_changed,
            pre_pages,
        }
    }
}
