//! DirectWrite layout and text-renderer COM vtables for `system_text::win32`.
//!
//! Every IID, slot offset, and calling convention matches Windows SDK `10.0.26100.0` `um/dwrite.h`
//! and is locked with compile-time `size_of` slot-count assertions.

#![allow(unsafe_code)]
#![allow(non_snake_case)]
#![allow(non_camel_case_types)]
#![allow(non_upper_case_globals)]
#![allow(dead_code)]

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::slice;
use core::sync::atomic::AtomicU32;

use rune_core::com::{
    ComInterface, ComPtr, ComServer, Guid, HResult, IUnknownVtbl, ffi_guard_or,
    iunknown_vtbl_for_slot,
};
use windows_sys::core::{BOOL, PCWSTR};

use super::{GlyphPlacement, MAX_CACHED_FACES, ShapedLine, is_valid_size};
use crate::dwrite_com::{
    DWRITE_FONT_STYLE, DWRITE_GLYPH_OFFSET, DWRITE_GLYPH_RUN, DWRITE_MATRIX, DWRITE_MEASURING_MODE,
    DWRITE_TEXT_ANTIALIAS_MODE, DWRITE_TEXTURE_TYPE, IDWriteFontFace,
};

pub(super) type DWRITE_WORD_WRAPPING = i32;

pub(super) const DWRITE_FONT_STYLE_ITALIC: DWRITE_FONT_STYLE = 2;
pub(super) const DWRITE_WORD_WRAPPING_WRAP: DWRITE_WORD_WRAPPING = 0;
pub(super) const DWRITE_WORD_WRAPPING_NO_WRAP: DWRITE_WORD_WRAPPING = 1;
pub(super) const DWRITE_TEXT_ANTIALIAS_MODE_GRAYSCALE: DWRITE_TEXT_ANTIALIAS_MODE = 1;
pub(super) const DWRITE_TEXTURE_ALIASED_1x1: DWRITE_TEXTURE_TYPE = 0;

/// Win32 `HRESULT_FROM_WIN32(ERROR_INSUFFICIENT_BUFFER)` returned by `GetLineMetrics` when
/// probing the required line count.
pub(super) const E_NOT_SUFFICIENT_BUFFER: i32 = 0x8007_007Au32 as i32;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct DWRITE_LINE_METRICS {
    pub length: u32,
    pub trailingWhitespaceLength: u32,
    pub newlineLength: u32,
    pub height: f32,
    pub baseline: f32,
    pub isTrimmed: BOOL,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct DWRITE_TEXT_METRICS {
    pub left: f32,
    pub top: f32,
    pub width: f32,
    pub widthIncludingTrailingWhitespace: f32,
    pub height: f32,
    pub layoutWidth: f32,
    pub layoutHeight: f32,
    pub maxBidiReorderingDepth: u32,
    pub lineCount: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct DWRITE_GLYPH_RUN_DESCRIPTION {
    pub localeName: PCWSTR,
    pub string: PCWSTR,
    pub stringLength: u32,
    pub clusterMap: *const u16,
    pub textPosition: u32,
}

#[repr(C)]
pub(super) struct IDWriteTextFormatVtbl {
    pub base: IUnknownVtbl,
    pub _slots_3_4: [usize; 2],
    pub SetWordWrapping: unsafe extern "system" fn(*mut c_void, DWRITE_WORD_WRAPPING) -> HResult,
    pub _slots_6_27: [usize; 22],
}

pub(super) struct IDWriteTextFormat;

// SAFETY: `IDWriteTextFormatVtbl` begins with `IUnknownVtbl` and matches `dwrite.h` (`28` slots).
unsafe impl ComInterface for IDWriteTextFormat {
    type Vtbl = IDWriteTextFormatVtbl;
    const IID: Guid = Guid::from_u128(0x9c906818_31d7_4fd3_a151_7c5e225db55a);
}

#[repr(C)]
pub(super) struct IDWriteTextLayoutVtbl {
    pub base: IDWriteTextFormatVtbl,
    pub _slots_28_57: [usize; 30],
    pub Draw: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void, f32, f32) -> HResult,
    pub GetLineMetrics: unsafe extern "system" fn(
        *mut c_void,
        *mut DWRITE_LINE_METRICS,
        u32,
        *mut u32,
    ) -> HResult,
    pub GetMetrics: unsafe extern "system" fn(*mut c_void, *mut DWRITE_TEXT_METRICS) -> HResult,
    pub _slots_61_66: [usize; 6],
}

pub(super) struct IDWriteTextLayout;

// SAFETY: `IDWriteTextLayoutVtbl` embeds `IDWriteTextFormatVtbl` and matches `dwrite.h` (`67` slots).
unsafe impl ComInterface for IDWriteTextLayout {
    type Vtbl = IDWriteTextLayoutVtbl;
    const IID: Guid = Guid::from_u128(0x53737037_6d14_410b_9bfe_0b182bb70961);
}

#[repr(C)]
pub(super) struct IDWritePixelSnappingVtbl {
    pub base: IUnknownVtbl,
    pub IsPixelSnappingDisabled:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut BOOL) -> HResult,
    pub GetCurrentTransform:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut DWRITE_MATRIX) -> HResult,
    pub GetPixelsPerDip: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut f32) -> HResult,
}

pub(super) struct IDWritePixelSnapping;

// SAFETY: `IDWritePixelSnappingVtbl` begins with `IUnknownVtbl` and matches `dwrite.h` (`6` slots).
unsafe impl ComInterface for IDWritePixelSnapping {
    type Vtbl = IDWritePixelSnappingVtbl;
    const IID: Guid = Guid::from_u128(0xeaf3a2da_ecf4_4d24_b644_b34f6842024b);
}

#[repr(C)]
pub(super) struct IDWriteTextRendererVtbl {
    pub base: IDWritePixelSnappingVtbl,
    pub DrawGlyphRun: unsafe extern "system" fn(
        *mut c_void,
        *mut c_void,
        f32,
        f32,
        DWRITE_MEASURING_MODE,
        *const DWRITE_GLYPH_RUN,
        *const DWRITE_GLYPH_RUN_DESCRIPTION,
        *mut c_void,
    ) -> HResult,
    pub DrawUnderline:
        unsafe extern "system" fn(*mut c_void, *mut c_void, f32, f32, *const c_void, *mut c_void) -> HResult,
    pub DrawStrikethrough:
        unsafe extern "system" fn(*mut c_void, *mut c_void, f32, f32, *const c_void, *mut c_void) -> HResult,
    pub DrawInlineObject: unsafe extern "system" fn(
        *mut c_void,
        *mut c_void,
        f32,
        f32,
        *mut c_void,
        BOOL,
        BOOL,
        *mut c_void,
    ) -> HResult,
}

pub(super) struct IDWriteTextRenderer;

// SAFETY: `IDWriteTextRendererVtbl` embeds `IDWritePixelSnappingVtbl` and matches `dwrite.h`
// (`10` slots).
unsafe impl ComInterface for IDWriteTextRenderer {
    type Vtbl = IDWriteTextRendererVtbl;
    const IID: Guid = Guid::from_u128(0xef8a8135_5cc6_45fe_8825_c5a0724eb819);
}

const _: () = {
    assert!(size_of::<IDWriteTextFormatVtbl>() == 28 * size_of::<usize>());
    assert!(size_of::<IDWriteTextLayoutVtbl>() == 67 * size_of::<usize>());
    assert!(size_of::<IDWritePixelSnappingVtbl>() == 6 * size_of::<usize>());
    assert!(size_of::<IDWriteTextRendererVtbl>() == 10 * size_of::<usize>());
    assert!(size_of::<DWRITE_LINE_METRICS>() == 24);
    assert!(size_of::<DWRITE_TEXT_METRICS>() == 36);
};

pub(super) fn read_line_metrics(layout: &ComPtr<IDWriteTextLayout>) -> Option<Vec<DWRITE_LINE_METRICS>> {
    let mut actual = 0u32;
    // SAFETY: `layout` is a live `IDWriteTextLayout`; passing null/0 queries the required count.
    let probe = unsafe { (layout.vtbl().GetLineMetrics)(layout.as_raw(), ptr::null_mut(), 0, &mut actual) };
    if probe.is_err() && probe.0 != E_NOT_SUFFICIENT_BUFFER {
        return None;
    }
    if actual == 0 {
        return Some(Vec::new());
    }
    let mut buf = vec![DWRITE_LINE_METRICS::default(); actual as usize];
    let mut written = 0u32;
    // SAFETY: `buf` has space for `actual` `DWRITE_LINE_METRICS` entries.
    let hr = unsafe { (layout.vtbl().GetLineMetrics)(layout.as_raw(), buf.as_mut_ptr(), actual, &mut written) };
    if hr.is_err() {
        return None;
    }
    buf.truncate((written as usize).min(buf.len()));
    Some(buf)
}

pub(super) fn read_text_metrics(layout: &ComPtr<IDWriteTextLayout>) -> Option<DWRITE_TEXT_METRICS> {
    let mut metrics = DWRITE_TEXT_METRICS::default();
    // SAFETY: `layout` is a live `IDWriteTextLayout` and `metrics` is writable.
    let hr = unsafe { (layout.vtbl().GetMetrics)(layout.as_raw(), &mut metrics) };
    hr.is_ok().then_some(metrics)
}

#[derive(Clone)]
pub(super) struct CachedFace {
    pub(super) face: ComPtr<IDWriteFontFace>,
    requested_size_bits: u32,
    em_size: f32,
}

impl CachedFace {
    #[inline]
    pub(super) fn effective_em_size(&self, requested: f32) -> f32 {
        if requested.to_bits() == self.requested_size_bits { self.em_size } else { requested }
    }
}

pub(super) struct CollectState<'a> {
    pub(super) faces: &'a mut Vec<CachedFace>,
    pub(super) lines: &'a mut [ShapedLine],
    pub(super) line_starts: &'a [u32],
    pub(super) utf16_to_utf8: &'a [u32],
    pub(super) requested_size: f32,
    pub(super) cluster_scratch: Vec<u32>,
}

impl CollectState<'_> {
    fn intern_face(&mut self, raw_face: *mut c_void, raw_em_size: f32) -> Option<(u32, f32)> {
        if raw_face.is_null() {
            return None;
        }
        let em_size = if is_valid_size(raw_em_size) { raw_em_size } else { self.requested_size };
        let req_bits = self.requested_size.to_bits();
        let em_bits = em_size.to_bits();
        if let Some(pos) = self.faces.iter().position(|f| {
            f.face.as_raw() == raw_face
                && f.requested_size_bits == req_bits
                && f.em_size.to_bits() == em_bits
        }) {
            return Some((u32::try_from(pos).ok()?, em_size));
        }
        if self.faces.len() >= MAX_CACHED_FACES {
            return None;
        }
        // SAFETY: DirectWrite supplies a live `IDWriteFontFace` pointer for the duration of
        // `DrawGlyphRun`; `from_raw_add_ref` takes an owned reference.
        let owned = unsafe { ComPtr::<IDWriteFontFace>::from_raw_add_ref(raw_face) }?;
        let id = u32::try_from(self.faces.len()).ok()?;
        self.faces.push(CachedFace { face: owned, requested_size_bits: req_bits, em_size });
        Some((id, em_size))
    }

    fn target_line(&mut self, text_pos: Option<u32>, baseline_y: f32) -> Option<&mut ShapedLine> {
        if self.lines.is_empty() {
            return None;
        }
        if let Some(pos) = text_pos {
            let idx = self.line_starts.partition_point(|&start| start <= pos).saturating_sub(1);
            if idx < self.lines.len() {
                return Some(&mut self.lines[idx]);
            }
        }
        let mut best_idx = 0usize;
        let mut best_dist = f32::INFINITY;
        for (i, line) in self.lines.iter().enumerate() {
            let dist = (line.baseline_y - baseline_y).abs();
            if dist < best_dist {
                best_dist = dist;
                best_idx = i;
            }
        }
        self.lines.get_mut(best_idx)
    }

    fn utf16_offset_to_utf8(&self, utf16_idx: u32) -> u32 {
        let last = self.utf16_to_utf8.last().copied().unwrap_or(0);
        self.utf16_to_utf8.get(utf16_idx as usize).copied().unwrap_or(last)
    }
}

#[repr(C)]
pub(super) struct RendererCom {
    vtbl: *const IDWriteTextRendererVtbl,
    refs: AtomicU32,
}

// SAFETY: `RendererCom` is `#[repr(C)]` with a single `IDWriteTextRendererVtbl` at slot 0,
// heap-allocated via `Box::into_raw` with initial refcount `1`, and answers `IDWriteTextRenderer`
// and `IDWritePixelSnapping` (with `IUnknown` handled by `iunknown_vtbl_for_slot`).
unsafe impl ComServer for RendererCom {
    fn ref_count(&self) -> &AtomicU32 {
        &self.refs
    }

    unsafe fn query_interface(this: *mut Self, iid: &Guid) -> Option<*mut c_void> {
        if *iid == IDWriteTextRenderer::IID || *iid == IDWritePixelSnapping::IID {
            Some(this.cast::<c_void>())
        } else {
            None
        }
    }
}

impl RendererCom {
    const VTBL: IDWriteTextRendererVtbl = IDWriteTextRendererVtbl {
        base: IDWritePixelSnappingVtbl {
            base: iunknown_vtbl_for_slot::<Self, 0>(),
            IsPixelSnappingDisabled: Self::is_pixel_snapping_disabled,
            GetCurrentTransform: Self::get_current_transform,
            GetPixelsPerDip: Self::get_pixels_per_dip,
        },
        DrawGlyphRun: Self::draw_glyph_run,
        DrawUnderline: Self::noop_decor,
        DrawStrikethrough: Self::noop_decor,
        DrawInlineObject: Self::noop_inline,
    };

    pub(super) fn create() -> ComPtr<IDWriteTextRenderer> {
        let raw = Box::into_raw(Box::new(Self { vtbl: &Self::VTBL, refs: AtomicU32::new(1) }))
            .cast::<c_void>();
        // SAFETY: `raw` is a non-null `RendererCom` beginning with `IDWriteTextRendererVtbl`.
        unsafe { ComPtr::from_raw(raw).unwrap_unchecked() }
    }

    unsafe extern "system" fn is_pixel_snapping_disabled(
        _this: *mut c_void,
        _ctx: *mut c_void,
        is_disabled: *mut BOOL,
    ) -> HResult {
        if is_disabled.is_null() {
            return HResult::E_POINTER;
        }
        ffi_guard_or(HResult::E_FAIL, || {
            // SAFETY: `is_disabled` was verified non-null above.
            unsafe { is_disabled.write(0) };
            Ok(())
        })
    }

    unsafe extern "system" fn get_current_transform(
        _this: *mut c_void,
        _ctx: *mut c_void,
        transform: *mut DWRITE_MATRIX,
    ) -> HResult {
        if transform.is_null() {
            return HResult::E_POINTER;
        }
        ffi_guard_or(HResult::E_FAIL, || {
            // SAFETY: `transform` was verified non-null above.
            unsafe {
                transform.write(DWRITE_MATRIX { m11: 1.0, m12: 0.0, m21: 0.0, m22: 1.0, dx: 0.0, dy: 0.0 });
            }
            Ok(())
        })
    }

    unsafe extern "system" fn get_pixels_per_dip(
        _this: *mut c_void,
        _ctx: *mut c_void,
        pixels_per_dip: *mut f32,
    ) -> HResult {
        if pixels_per_dip.is_null() {
            return HResult::E_POINTER;
        }
        ffi_guard_or(HResult::E_FAIL, || {
            // SAFETY: `pixels_per_dip` was verified non-null above.
            unsafe { pixels_per_dip.write(1.0) };
            Ok(())
        })
    }

    unsafe extern "system" fn draw_glyph_run(
        _this: *mut c_void,
        ctx: *mut c_void,
        baseline_origin_x: f32,
        baseline_origin_y: f32,
        _measuring_mode: DWRITE_MEASURING_MODE,
        glyph_run: *const DWRITE_GLYPH_RUN,
        glyph_run_desc: *const DWRITE_GLYPH_RUN_DESCRIPTION,
        _client_effect: *mut c_void,
    ) -> HResult {
        if ctx.is_null() || glyph_run.is_null() {
            return HResult::E_POINTER;
        }
        ffi_guard_or(HResult::E_FAIL, || {
            // SAFETY: `ctx` points to the stack-local `CollectState` passed to `Draw` and
            // `glyph_run` is non-null and valid for this callback.
            let state = unsafe { &mut *ctx.cast::<CollectState<'_>>() };
            // SAFETY: `glyph_run` was verified non-null above.
            let run = unsafe { *glyph_run };
            let count = run.glyphCount as usize;
            if count == 0 || run.glyphIndices.is_null() {
                return Ok(());
            }
            let Some((font_id, em_size)) = state.intern_face(run.fontFace, run.fontEmSize) else {
                return Err(HResult::E_FAIL);
            };
            // SAFETY: DirectWrite guarantees `glyphIndices` has `count` elements.
            let indices = unsafe { slice::from_raw_parts(run.glyphIndices, count) };
            let advances = if run.glyphAdvances.is_null() {
                None
            } else {
                // SAFETY: When non-null, `glyphAdvances` has `count` elements.
                Some(unsafe { slice::from_raw_parts(run.glyphAdvances, count) })
            };
            let offsets = if run.glyphOffsets.is_null() {
                None
            } else {
                // SAFETY: When non-null, `glyphOffsets` has `count` elements.
                Some(unsafe { slice::from_raw_parts(run.glyphOffsets, count) })
            };

            let (base_pos, text_pos_opt) = if glyph_run_desc.is_null() {
                (0u32, None)
            } else {
                // SAFETY: `glyph_run_desc` was verified non-null above.
                let desc = unsafe { *glyph_run_desc };
                state.cluster_scratch.clear();
                state.cluster_scratch.resize(count, u32::MAX);
                if !desc.clusterMap.is_null() && desc.stringLength > 0 {
                    // SAFETY: `clusterMap` has `desc.stringLength` elements when non-null.
                    let cmap = unsafe { slice::from_raw_parts(desc.clusterMap, desc.stringLength as usize) };
                    for (i, &gi) in cmap.iter().enumerate() {
                        let gi = gi as usize;
                        if gi < count {
                            let pos = desc.textPosition.saturating_add(i as u32);
                            state.cluster_scratch[gi] = state.cluster_scratch[gi].min(pos);
                        }
                    }
                }
                let mut prev = desc.textPosition;
                for slot in &mut state.cluster_scratch {
                    if *slot == u32::MAX {
                        *slot = prev;
                    } else {
                        prev = *slot;
                    }
                }
                (desc.textPosition, Some(desc.textPosition))
            };
            if glyph_run_desc.is_null() {
                state.cluster_scratch.clear();
                state.cluster_scratch.resize(count, base_pos);
            }

            let rtl = (run.bidiLevel & 1) != 0;
            let mut pen_x = baseline_origin_x;
            let mut run_max_x = baseline_origin_x;
            let mut emitted = Vec::with_capacity(count);
            for (i, &glyph_id) in indices.iter().enumerate() {
                let adv = advances.map_or(0.0, |a| a[i]);
                let off = offsets.map_or_else(DWRITE_GLYPH_OFFSET::default, |o| o[i]);
                let x = if rtl {
                    pen_x -= adv;
                    pen_x - off.advanceOffset
                } else {
                    let gx = pen_x + off.advanceOffset;
                    pen_x += adv;
                    gx
                };
                run_max_x = run_max_x.max(pen_x).max(x + adv);
                let utf16_pos = state.cluster_scratch[i];
                let cluster = state.utf16_offset_to_utf8(utf16_pos);
                emitted.push(GlyphPlacement {
                    font_id,
                    glyph_id,
                    x,
                    y: baseline_origin_y - off.ascenderOffset,
                    advance: adv.max(0.0),
                    em_size,
                    cluster,
                });
            }
            if let Some(line) = state.target_line(text_pos_opt, baseline_origin_y) {
                line.glyphs.extend(emitted);
                line.width = line.width.max(run_max_x.max(0.0));
            }
            Ok(())
        })
    }

    unsafe extern "system" fn noop_decor(
        _this: *mut c_void,
        _ctx: *mut c_void,
        _x: f32,
        _y: f32,
        _decor: *const c_void,
        _effect: *mut c_void,
    ) -> HResult {
        HResult::S_OK
    }

    unsafe extern "system" fn noop_inline(
        _this: *mut c_void,
        _ctx: *mut c_void,
        _x: f32,
        _y: f32,
        _obj: *mut c_void,
        _sideways: BOOL,
        _rtl: BOOL,
        _effect: *mut c_void,
    ) -> HResult {
        HResult::S_OK
    }
}
