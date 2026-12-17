//! Runtime `dlopen` FFI definitions (`libfontconfig.so.1`, `libfreetype.so.6`) for `system_text::linux`.
//!
//! Dynamically loads `libfontconfig.so.1` and `libfreetype.so.6` via `libc::dlopen` into
//! process-lifetime `OnceLock` tables (zero link-time external font/shaping crates). Every bitmap
//! read checks `buffer`, `pitch`, `width`, `rows`, and `pixel_mode` before indexing.

#![allow(unsafe_code)]
#![deny(unsafe_op_in_unsafe_fn)]
#![allow(non_snake_case)]
#![allow(dead_code)]

use core::ffi::{CStr, c_char, c_int, c_long, c_short, c_uchar, c_uint, c_ulong, c_ushort, c_void};
use core::mem;
use std::sync::OnceLock;


pub(super) const FC_RESULT_MATCH: c_int = 0;
pub(super) const FC_MATCH_PATTERN: c_int = 0;
pub(super) const FC_SLANT_ROMAN: c_int = 0;
pub(super) const FC_SLANT_ITALIC: c_int = 100;

pub(super) const FT_FACE_FLAG_KERNING: c_long = 1 << 6;
pub(super) const FT_LOAD_DEFAULT: i32 = 0;
pub(super) const FT_KERNING_DEFAULT: c_uint = 0;
pub(super) const FT_RENDER_MODE_NORMAL: c_uint = 0;
pub(super) const FT_PIXEL_MODE_MONO: c_uchar = 1;
pub(super) const FT_PIXEL_MODE_GRAY: c_uchar = 2;


#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct FtVector {
    pub(super) x: c_long,
    pub(super) y: c_long,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct FtBBox {
    pub(super) x_min: c_long,
    pub(super) y_min: c_long,
    pub(super) x_max: c_long,
    pub(super) y_max: c_long,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct FtGeneric {
    pub(super) data: *mut c_void,
    pub(super) finalizer: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct FtListRec {
    pub(super) head: *mut c_void,
    pub(super) tail: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct FtBitmap {
    pub(super) rows: c_uint,
    pub(super) width: c_uint,
    pub(super) pitch: c_int,
    pub(super) buffer: *mut c_uchar,
    pub(super) num_grays: c_ushort,
    pub(super) pixel_mode: c_uchar,
    pub(super) palette_mode: c_uchar,
    pub(super) palette: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct FtOutline {
    pub(super) n_contours: c_ushort,
    pub(super) n_points: c_ushort,
    pub(super) points: *mut FtVector,
    pub(super) tags: *mut c_uchar,
    pub(super) contours: *mut c_ushort,
    pub(super) flags: c_int,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct FtGlyphMetrics {
    pub(super) width: c_long,
    pub(super) height: c_long,
    pub(super) hori_bearing_x: c_long,
    pub(super) hori_bearing_y: c_long,
    pub(super) hori_advance: c_long,
    pub(super) vert_bearing_x: c_long,
    pub(super) vert_bearing_y: c_long,
    pub(super) vert_advance: c_long,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct FtSizeMetrics {
    pub(super) x_ppem: c_ushort,
    pub(super) y_ppem: c_ushort,
    pub(super) x_scale: c_long,
    pub(super) y_scale: c_long,
    pub(super) ascender: c_long,
    pub(super) descender: c_long,
    pub(super) height: c_long,
    pub(super) max_advance: c_long,
}

#[repr(C)]
pub(super) struct FtSizeRec {
    pub(super) face: *mut FtFaceRec,
    pub(super) generic: FtGeneric,
    pub(super) metrics: FtSizeMetrics,
    pub(super) internal: *mut c_void,
}

#[repr(C)]
pub(super) struct FtGlyphSlotRec {
    pub(super) library: *mut c_void,
    pub(super) face: *mut FtFaceRec,
    pub(super) next: *mut FtGlyphSlotRec,
    pub(super) glyph_index: c_uint,
    pub(super) generic: FtGeneric,
    pub(super) metrics: FtGlyphMetrics,
    pub(super) linear_hori_advance: c_long,
    pub(super) linear_vert_advance: c_long,
    pub(super) advance: FtVector,
    pub(super) format: c_uint,
    pub(super) bitmap: FtBitmap,
    pub(super) bitmap_left: c_int,
    pub(super) bitmap_top: c_int,
    pub(super) outline: FtOutline,
    pub(super) num_subglyphs: c_uint,
    pub(super) subglyphs: *mut c_void,
    pub(super) control_data: *mut c_void,
    pub(super) control_len: c_long,
    pub(super) lsb_delta: c_long,
    pub(super) rsb_delta: c_long,
    pub(super) other: *mut c_void,
    pub(super) internal: *mut c_void,
}

#[repr(C)]
pub(super) struct FtFaceRec {
    pub(super) num_faces: c_long,
    pub(super) face_index: c_long,
    pub(super) face_flags: c_long,
    pub(super) style_flags: c_long,
    pub(super) num_glyphs: c_long,
    pub(super) family_name: *mut c_char,
    pub(super) style_name: *mut c_char,
    pub(super) num_fixed_sizes: c_int,
    pub(super) available_sizes: *mut c_void,
    pub(super) num_charmaps: c_int,
    pub(super) charmaps: *mut c_void,
    pub(super) generic: FtGeneric,
    pub(super) bbox: FtBBox,
    pub(super) units_per_em: c_ushort,
    pub(super) ascender: c_short,
    pub(super) descender: c_short,
    pub(super) height: c_short,
    pub(super) max_advance_width: c_short,
    pub(super) max_advance_height: c_short,
    pub(super) underline_position: c_short,
    pub(super) underline_thickness: c_short,
    pub(super) glyph: *mut FtGlyphSlotRec,
    pub(super) size: *mut FtSizeRec,
    pub(super) charmap: *mut c_void,
    pub(super) driver: *mut c_void,
    pub(super) memory: *mut c_void,
    pub(super) stream: *mut c_void,
    pub(super) sizes_list: FtListRec,
    pub(super) autohint: FtGeneric,
    pub(super) extensions: *mut c_void,
    pub(super) internal: *mut c_void,
}

pub(super) struct FcLib {
    pub(super) init_load_config_and_fonts: unsafe extern "C" fn() -> *mut c_void,
    pub(super) config_destroy: unsafe extern "C" fn(*mut c_void),
    pub(super) pattern_create: unsafe extern "C" fn() -> *mut c_void,
    pub(super) pattern_destroy: unsafe extern "C" fn(*mut c_void),
    pub(super) pattern_add_string: unsafe extern "C" fn(*mut c_void, *const c_char, *const u8) -> c_int,
    pub(super) pattern_add_integer: unsafe extern "C" fn(*mut c_void, *const c_char, c_int) -> c_int,
    pub(super) config_substitute: unsafe extern "C" fn(*mut c_void, *mut c_void, c_int) -> c_int,
    pub(super) default_substitute: unsafe extern "C" fn(*mut c_void),
    pub(super) font_match: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_int) -> *mut c_void,
    pub(super) pattern_get_string:
        unsafe extern "C" fn(*const c_void, *const c_char, c_int, *mut *const c_char) -> c_int,
    pub(super) pattern_get_integer:
        unsafe extern "C" fn(*const c_void, *const c_char, c_int, *mut c_int) -> c_int,
}

// SAFETY: Function pointers from a process-lifetime `dlopen` handle are immutable and thread-safe.
unsafe impl Send for FcLib {}
// SAFETY: Same as above.
unsafe impl Sync for FcLib {}

pub(super) struct FtLib {
    pub(super) init_freetype: unsafe extern "C" fn(*mut *mut c_void) -> c_int,
    pub(super) done_freetype: unsafe extern "C" fn(*mut c_void) -> c_int,
    pub(super) new_face: unsafe extern "C" fn(*mut c_void, *const c_char, c_long, *mut *mut FtFaceRec) -> c_int,
    pub(super) done_face: unsafe extern "C" fn(*mut FtFaceRec) -> c_int,
    pub(super) set_pixel_sizes: unsafe extern "C" fn(*mut FtFaceRec, c_uint, c_uint) -> c_int,
    pub(super) get_char_index: unsafe extern "C" fn(*mut FtFaceRec, c_ulong) -> c_uint,
    pub(super) get_kerning:
        unsafe extern "C" fn(*mut FtFaceRec, c_uint, c_uint, c_uint, *mut FtVector) -> c_int,
    pub(super) load_glyph: unsafe extern "C" fn(*mut FtFaceRec, c_uint, i32) -> c_int,
    pub(super) render_glyph: unsafe extern "C" fn(*mut FtGlyphSlotRec, c_uint) -> c_int,
}

// SAFETY: Function pointers from a process-lifetime `dlopen` handle are immutable and thread-safe.
unsafe impl Send for FtLib {}
// SAFETY: Same as above.
unsafe impl Sync for FtLib {}

unsafe fn load_sym<T: Copy>(handle: *mut c_void, name: &CStr) -> Option<T> {
    // SAFETY: Caller passes a valid `dlopen` handle and NUL-terminated symbol name.
    let sym = unsafe { libc::dlsym(handle, name.as_ptr()) };
    if sym.is_null() {
        return None;
    }
    // SAFETY: `T` is a C function pointer of identical size to `*mut c_void`.
    Some(unsafe { mem::transmute_copy(&sym) })
}

fn dlopen_any(names: &[&CStr]) -> Option<*mut c_void> {
    for name in names {
        // SAFETY: Static NUL-terminated soname; `RTLD_LOCAL` avoids polluting global symbols.
        let h = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
        if !h.is_null() {
            return Some(h);
        }
    }
    None
}

pub(super) fn fc_lib() -> Option<&'static FcLib> {
    static LIB: OnceLock<Option<FcLib>> = OnceLock::new();
    LIB.get_or_init(|| {
        let handle = dlopen_any(&[c"libfontconfig.so.1", c"libfontconfig.so"])?;
        // SAFETY: Symbol signatures match `<fontconfig/fontconfig.h>`.
        let loaded = (|| unsafe {
            Some(FcLib {
                init_load_config_and_fonts: load_sym(handle, c"FcInitLoadConfigAndFonts")?,
                config_destroy: load_sym(handle, c"FcConfigDestroy")?,
                pattern_create: load_sym(handle, c"FcPatternCreate")?,
                pattern_destroy: load_sym(handle, c"FcPatternDestroy")?,
                pattern_add_string: load_sym(handle, c"FcPatternAddString")?,
                pattern_add_integer: load_sym(handle, c"FcPatternAddInteger")?,
                config_substitute: load_sym(handle, c"FcConfigSubstitute")?,
                default_substitute: load_sym(handle, c"FcDefaultSubstitute")?,
                font_match: load_sym(handle, c"FcFontMatch")?,
                pattern_get_string: load_sym(handle, c"FcPatternGetString")?,
                pattern_get_integer: load_sym(handle, c"FcPatternGetInteger")?,
            })
        })();
        if loaded.is_none() {
            // SAFETY: No pointers from `handle` escaped; safe to close on partial resolution.
            unsafe { libc::dlclose(handle) };
        }
        loaded
    })
    .as_ref()
}

pub(super) fn ft_lib() -> Option<&'static FtLib> {
    static LIB: OnceLock<Option<FtLib>> = OnceLock::new();
    LIB.get_or_init(|| {
        let handle = dlopen_any(&[c"libfreetype.so.6", c"libfreetype.so"])?;
        // SAFETY: Symbol signatures match `<freetype/freetype.h>`.
        let loaded = (|| unsafe {
            Some(FtLib {
                init_freetype: load_sym(handle, c"FT_Init_FreeType")?,
                done_freetype: load_sym(handle, c"FT_Done_FreeType")?,
                new_face: load_sym(handle, c"FT_New_Face")?,
                done_face: load_sym(handle, c"FT_Done_Face")?,
                set_pixel_sizes: load_sym(handle, c"FT_Set_Pixel_Sizes")?,
                get_char_index: load_sym(handle, c"FT_Get_Char_Index")?,
                get_kerning: load_sym(handle, c"FT_Get_Kerning")?,
                load_glyph: load_sym(handle, c"FT_Load_Glyph")?,
                render_glyph: load_sym(handle, c"FT_Render_Glyph")?,
            })
        })();
        if loaded.is_none() {
            // SAFETY: No pointers from `handle` escaped; safe to close on partial resolution.
            unsafe { libc::dlclose(handle) };
        }
        loaded
    })
    .as_ref()
}
