//! Conservative header-only opacity probing (all targets) and RAII `ImageBitmap` backing
//! (`wasm32-unknown-unknown` + `web-browser`) for zero-readback standalone image uploads.

const MAX_HEADER_CHUNKS: usize = 4096;
const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
const PNG_MAX_CHUNK_LEN: usize = 0x7FFF_FFFF;

/// Returns `true` only when the encoded image header proves every pixel is fully opaque
/// (`alpha == 255`) without decoding pixels:
///
/// - JPEG (`FF D8`)
/// - PNG with color type `0` (gray), `2` (RGB), or `3` (indexed) reaching `IDAT` cleanly within
///   `<= 4096` chunks and with no `tRNS` chunk
/// - WebP simple lossy `VP8 ` (valid keyframe, no alpha) or clean `VP8X` (`(flags & 0x12) == 0`,
///   no `ALPH`/`ANIM`/`ANMF`/`VP8L`, and a valid `VP8 ` chunk). `VP8L`'s bit-28 `alpha_is_used` is
///   advisory rather than mathematical proof of opacity, so all `VP8L` images return `false`.
/// - Uncompressed `BI_RGB` BMP (`dib_size >= 40`, `compression == 0`) with `bpp` in `{1, 4, 8, 24}`
///
/// Returns `false` conservatively for all other formats, unknown chunks, or malformed/truncated
/// headers.
#[cfg_attr(
    not(any(
        test,
        all(
            target_arch = "wasm32",
            target_os = "unknown",
            feature = "web-browser",
            not(target_feature = "atomics"),
        )
    )),
    allow(dead_code)
)]
pub(crate) fn header_proven_opaque(bytes: &[u8]) -> bool {
    if bytes.starts_with(&[0xFF, 0xD8]) {
        return true;
    }
    if bytes.starts_with(PNG_SIGNATURE) {
        return png_proven_opaque(bytes);
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return webp_proven_opaque(bytes);
    }
    if bytes.starts_with(b"BM") {
        return bmp_proven_opaque(bytes);
    }
    false
}

fn png_proven_opaque(bytes: &[u8]) -> bool {
    let mut offset = PNG_SIGNATURE.len();
    for chunk_idx in 0..MAX_HEADER_CHUNKS {
        let Some(data_start) = offset.checked_add(8) else { return false };
        let Some(hdr) = bytes.get(offset..data_start) else { return false };
        let len_u32 = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
        let Ok(len) = usize::try_from(len_u32) else { return false };
        if len > PNG_MAX_CHUNK_LEN {
            return false;
        }
        let kind = &hdr[4..8];
        let Some(data_end) = data_start.checked_add(len) else { return false };
        let Some(next) = data_end.checked_add(4) else { return false };
        if next > bytes.len() {
            return false;
        }
        if chunk_idx == 0 {
            if kind != b"IHDR" || len != 13 {
                return false;
            }
            let color_type = bytes[data_start + 9];
            if !matches!(color_type, 0 | 2 | 3) {
                return false;
            }
        } else if kind == b"IHDR" || kind == b"tRNS" || kind == b"IEND" {
            return false;
        } else if kind == b"IDAT" {
            return true;
        }
        offset = next;
    }
    false
}

fn read_strict_riff_chunk(bytes: &[u8], pos: usize, limit: usize) -> Option<([u8; 4], &[u8], usize)> {
    let data_start = pos.checked_add(8)?;
    if data_start > limit {
        return None;
    }
    let hdr = &bytes[pos..data_start];
    let fourcc = [hdr[0], hdr[1], hdr[2], hdr[3]];
    let len = usize::try_from(u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]])).ok()?;
    let padded = len.checked_add(len & 1)?;
    let data_end = data_start.checked_add(len)?;
    let next = data_start.checked_add(padded)?;
    if next > limit {
        return None;
    }
    Some((fourcc, &bytes[data_start..data_end], next))
}

fn vp8_valid_keyframe(payload: &[u8]) -> bool {
    payload.len() >= 10 && (payload[0] & 1) == 0 && payload[3..6] == [0x9D, 0x01, 0x2A]
}

fn webp_proven_opaque(bytes: &[u8]) -> bool {
    let Ok(riff_size) = usize::try_from(u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]))
    else {
        return false;
    };
    let Some(riff_end) = riff_size.checked_add(8) else { return false };
    if riff_end < 12 || riff_end != bytes.len() {
        return false;
    }
    let Some((first_tag, first_payload, mut pos)) = read_strict_riff_chunk(bytes, 12, riff_end)
    else {
        return false;
    };
    match &first_tag {
        b"VP8 " => pos == riff_end && vp8_valid_keyframe(first_payload),
        b"VP8X" => {
            if first_payload.len() != 10 {
                return false;
            }
            let flags = first_payload[0];
            // Bit 4 (0x10): Alpha, bit 1 (0x02): Animation.
            if (flags & 0x12) != 0 {
                return false;
            }
            let mut has_vp8 = false;
            let mut chunks = 0usize;
            while pos < riff_end {
                if chunks >= MAX_HEADER_CHUNKS {
                    return false;
                }
                chunks += 1;
                let Some((tag, payload, next)) = read_strict_riff_chunk(bytes, pos, riff_end)
                else {
                    return false;
                };
                match &tag {
                    b"ALPH" | b"ANIM" | b"ANMF" | b"VP8L" | b"VP8X" => return false,
                    b"VP8 " => {
                        if !vp8_valid_keyframe(payload) {
                            return false;
                        }
                        has_vp8 = true;
                    }
                    _ => {}
                }
                pos = next;
            }
            pos == riff_end && has_vp8
        }
        _ => false,
    }
}

fn bmp_proven_opaque(bytes: &[u8]) -> bool {
    if bytes.len() < 54 {
        return false;
    }
    let Ok(dib_size) = usize::try_from(u32::from_le_bytes([bytes[14], bytes[15], bytes[16], bytes[17]]))
    else {
        return false;
    };
    if dib_size < 40 {
        return false;
    }
    if 14usize.checked_add(dib_size).is_none_or(|end| end > bytes.len()) {
        return false;
    }
    let bpp = u16::from_le_bytes([bytes[28], bytes[29]]);
    let compression = u32::from_le_bytes([bytes[30], bytes[31], bytes[32], bytes[33]]);
    compression == 0 && matches!(bpp, 1 | 4 | 8 | 24)
}

#[cfg(all(
    target_arch = "wasm32",
    target_os = "unknown",
    feature = "web-browser",
    not(target_feature = "atomics"),
))]
pub(crate) use web::WebBitmap;

#[cfg(all(
    target_arch = "wasm32",
    target_os = "unknown",
    feature = "web-browser",
    not(target_feature = "atomics"),
))]
mod web {
    use std::any::Any;
    use std::num::NonZeroU32;
    use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
    use std::sync::{Mutex, OnceLock};

    use wasm_bindgen::JsCast;

    use crate::{IMAGE_CACHES_GAUGE, Mip, mips};

    static NEXT_REALM: AtomicU64 = AtomicU64::new(1);
    thread_local! {
        static REALM_ID: u64 = NEXT_REALM.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    fn current_realm() -> u64 {
        REALM_ID.with(|&id| id)
    }

    struct MaterializedFull {
        mip0: Mip,
        _mip0_lease: procwatch::Lease,
        sub: OnceLock<(Box<[Mip]>, procwatch::Lease)>,
    }

    struct TailPyramid {
        first_level: usize,
        mips: Box<[Mip]>,
        _lease: procwatch::Lease,
    }

    struct CachedScaledMip {
        level: usize,
        width: u32,
        height: u32,
        pixels: Box<[u8]>,
        _lease: procwatch::Lease,
    }

    /// RAII handle to a browser-decoded `ImageBitmap` registered in `from_url.js`.
    ///
    /// Keeps the `NonZeroU32` registry id in an `AtomicU32` (`0` once closed after full `mip0`
    /// materialization) so `WebBitmap` is `Send + Sync` with zero `unsafe`. Because each JS realm
    /// (window or Web Worker) owns an independent `liveBitmaps` map, `owner_realm` (`u64`) enforces
    /// the single-realm invariant: every JS registry lookup or close is gated on
    /// `self.owner_realm == current_realm()` so a foreign worker can never read or close an
    /// unrelated realm's entry.
    pub(crate) struct WebBitmap {
        width: u32,
        height: u32,
        single_level: bool,
        owner_realm: u64,
        bitmap_id: AtomicU32,
        full: OnceLock<Option<MaterializedFull>>,
        tail: OnceLock<Option<TailPyramid>>,
        scaled_cache: Mutex<Option<CachedScaledMip>>,
    }

    const _: () = {
        const fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<WebBitmap>();
    };

    impl WebBitmap {
        pub(crate) fn new(width: u32, height: u32, bitmap_id: NonZeroU32, single_level: bool) -> Self {
            Self {
                width,
                height,
                single_level,
                owner_realm: current_realm(),
                bitmap_id: AtomicU32::new(bitmap_id.get()),
                full: OnceLock::new(),
                tail: OnceLock::new(),
                scaled_cache: Mutex::new(None),
            }
        }

        #[inline]
        fn is_owner_realm(&self) -> bool {
            self.owner_realm == current_realm()
        }

        #[inline]
        pub(crate) fn size(&self) -> [u32; 2] {
            [self.width, self.height]
        }

        #[inline]
        pub(crate) fn is_single_level(&self) -> bool {
            self.single_level
        }

        #[inline]
        fn mip_count(&self) -> usize {
            if self.width == 0 || self.height == 0 {
                0
            } else if self.single_level {
                1
            } else {
                mips::mip_count_for(self.width, self.height)
            }
        }

        #[inline]
        fn bitmap_id(&self) -> Option<NonZeroU32> {
            if !self.is_owner_realm() {
                return None;
            }
            NonZeroU32::new(self.bitmap_id.load(Ordering::Acquire))
        }

        fn close_now(&self) {
            if !self.is_owner_realm() {
                return;
            }
            if let Some(id) = NonZeroU32::new(self.bitmap_id.swap(0, Ordering::AcqRel)) {
                super::super::close_bitmap(id.get());
            }
        }

        fn read_rgba_at(&self, w: u32, h: u32) -> Option<Vec<u8>> {
            let id = self.bitmap_id()?;
            let val = super::super::read_bitmap_rgba(id.get(), w, h).ok()?;
            if val.is_null() || val.is_undefined() {
                return None;
            }
            let arr = val.dyn_into::<js_sys::Uint8Array>().ok()?;
            let expected = usize::try_from(w)
                .ok()?
                .checked_mul(usize::try_from(h).ok()?)?
                .checked_mul(4)?;
            if arr.byte_length() as usize != expected {
                return None;
            }
            Some(arr.to_vec())
        }

        /// Returns `true` while the registered `ImageBitmap` is still live in the owning realm and
        /// `mip0` has not been materialized yet (zero JS calls or staging-canvas allocation).
        #[inline]
        pub(crate) fn has_live_bitmap(&self) -> bool {
            self.full.get().is_none() && self.bitmap_id().is_some()
        }

        /// Returns a boxed `wasm_bindgen::JsValue` (`ImageBitmap` or GPU-accelerated clamped
        /// canvas) for `Queue::copy_external_image_to_texture` while the bitmap is still live.
        pub(crate) fn take_external_gpu_source(&self, target_w: u32, target_h: u32) -> Option<Box<dyn Any>> {
            if target_w == 0 || target_h == 0 || self.full.get().is_some() {
                return None;
            }
            let id = self.bitmap_id()?;
            let val = super::super::acquire_bitmap_gpu_source(id.get(), target_w, target_h).ok()?;
            if val.is_null() || val.is_undefined() {
                return None;
            }
            Some(Box::new(val))
        }

        /// Releases any temporary clamped canvas allocated by [`Self::take_external_gpu_source`].
        #[inline]
        pub(crate) fn release_external_gpu_source(&self) {
            if self.is_owner_realm() {
                super::super::release_bitmap_gpu_source();
            }
        }

        /// Reads full-resolution straight-alpha sRGB RGBA8 directly from the live `ImageBitmap`
        /// when `mip0` has not been materialized yet, keeping the bitmap open.
        pub(crate) fn read_unmaterialized_straight_rgba(&self) -> Option<(u32, u32, Vec<u8>)> {
            if self.full.get().is_some() {
                return None;
            }
            let rgba = self.read_rgba_at(self.width, self.height)?;
            Some((self.width, self.height, rgba))
        }

        /// Reads and caches a single target-level linear-premultiplied RGBA8 buffer for the
        /// `CpuCanvas` fallback without materializing full-resolution `mip0` or closing the bitmap.
        pub(crate) fn read_scaled_premul_rgba(&self, level: usize, w: u32, h: u32) -> Option<Vec<u8>> {
            if self.full.get().is_some() || w == 0 || h == 0 {
                return None;
            }
            if crate::residency::is_budget_tail_level(w, h) {
                return self.get_tail_mip(level).map(|m| m.pixels.to_vec());
            }
            {
                let guard = self.scaled_cache.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(entry) = guard.as_ref()
                    && entry.level == level
                    && entry.width == w
                    && entry.height == h
                {
                    return Some(entry.pixels.to_vec());
                }
            }
            let straight = self.read_rgba_at(w, h)?;
            let (mip, _) = mips::build_mip0_owned_alive(w, h, straight, &|| true)?.ok()?;
            let out = mip.pixels.to_vec();
            let lease = IMAGE_CACHES_GAUGE.track(mip.pixels.len());
            *self.scaled_cache.lock().unwrap_or_else(|e| e.into_inner()) = Some(CachedScaledMip {
                level,
                width: w,
                height: h,
                pixels: mip.pixels,
                _lease: lease,
            });
            Some(out)
        }

        fn get_tail_mip(&self, level: usize) -> Option<&Mip> {
            let total = self.mip_count();
            let (first_lv, tw, th) = crate::residency::first_tail_level([self.width, self.height], total)?;
            if level < first_lv || level >= total {
                return None;
            }
            if !self.is_owner_realm() {
                let tail = self.tail.get().and_then(Option::as_ref)?;
                return tail.mips.get(level - tail.first_level);
            }
            let tail = self
                .tail
                .get_or_init(|| {
                    let straight = self.read_rgba_at(tw, th)?;
                    let (top, _) = mips::build_mip0_owned_alive(tw, th, straight, &|| true)?.ok()?;
                    let subs = mips::build_sub_mips(&top);
                    let mut all = Vec::with_capacity(1 + subs.len());
                    all.push(top);
                    all.extend(Vec::from(subs));
                    let bytes: usize = all.iter().map(|m| m.pixels.len()).sum();
                    let lease = IMAGE_CACHES_GAUGE.track(bytes);
                    Some(TailPyramid {
                        first_level: first_lv,
                        mips: all.into_boxed_slice(),
                        _lease: lease,
                    })
                })
                .as_ref()?;
            tail.mips.get(level - tail.first_level)
        }

        fn materialize_full(&self) -> Option<&MaterializedFull> {
            if !self.is_owner_realm() {
                return self.full.get().and_then(Option::as_ref);
            }
            self.full
                .get_or_init(|| {
                    let straight = self.read_rgba_at(self.width, self.height)?;
                    let (mip0, _) =
                        mips::build_mip0_owned_alive(self.width, self.height, straight, &|| true)?
                            .ok()?;
                    let lease = IMAGE_CACHES_GAUGE.track(mip0.pixels.len());
                    // Close the JS `ImageBitmap` once full CPU mip 0 is resident and discard any
                    // single-level scaled cache so we never retain two full-res copies.
                    self.close_now();
                    *self.scaled_cache.lock().unwrap_or_else(|e| e.into_inner()) = None;
                    Some(MaterializedFull { mip0, _mip0_lease: lease, sub: OnceLock::new() })
                })
                .as_ref()
        }

        pub(crate) fn get_mip(&self, level: usize) -> Option<&Mip> {
            let total = self.mip_count();
            if level >= total {
                return None;
            }
            if self.full.get().is_none() {
                let (mw, mh) = mips::mip_dimensions(self.width, self.height, level);
                if crate::residency::is_budget_tail_level(mw, mh) {
                    return self.get_tail_mip(level);
                }
            }
            let full = self.materialize_full()?;
            if level == 0 {
                return Some(&full.mip0);
            }
            let (subs, _) = full.sub.get_or_init(|| {
                let subs = mips::build_sub_mips(&full.mip0);
                let bytes: usize = subs.iter().map(|m| m.pixels.len()).sum();
                let lease = IMAGE_CACHES_GAUGE.track(bytes);
                (subs, lease)
            });
            subs.get(level - 1)
        }

        pub(crate) fn materialized_bytes(&self) -> usize {
            let full_bytes = self.full.get().and_then(Option::as_ref).map_or(0, |f| {
                let sub: usize = f
                    .sub
                    .get()
                    .map_or(0, |(subs, _)| subs.iter().map(|m| m.pixels.len()).sum());
                f.mip0.pixels.len().saturating_add(sub)
            });
            let tail_bytes = self
                .tail
                .get()
                .and_then(Option::as_ref)
                .map_or(0, |t| t.mips.iter().map(|m| m.pixels.len()).sum());
            let cached_bytes = self
                .scaled_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .map_or(0, |c| c.pixels.len());
            full_bytes.saturating_add(tail_bytes).saturating_add(cached_bytes)
        }
    }

    impl Drop for WebBitmap {
        fn drop(&mut self) {
            if !self.is_owner_realm() {
                return;
            }
            if let Some(id) = NonZeroU32::new(*self.bitmap_id.get_mut()) {
                super::super::close_bitmap(id.get());
            }
        }
    }
}

#[cfg(test)]
#[path = "bitmap_tests.rs"]
mod tests;
