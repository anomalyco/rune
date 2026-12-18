//! Runtime `dlopen("libfontconfig.so.1")` FFI backend for Linux and the BSDs, replacing
//! `yeslogic-fontconfig-sys` and `fontique/fontconfig-dlopen`.

#![allow(unsafe_code)]
#![deny(unsafe_op_in_unsafe_fn)]

use std::ffi::{CStr, CString, OsStr, c_char, c_double, c_int, c_uint, c_void};
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::ptr::NonNull;
use std::sync::OnceLock;

use rune_core::fx::FxHashMap;

use crate::fonts::aliases::{to_lowercase_owned, with_lowercase};
use crate::fonts::locale::{FallbackKey, Language, Script};

#[repr(C)]
struct FcConfig(c_void);
#[repr(C)]
struct FcPattern(c_void);
#[repr(C)]
struct FcLangSet(c_void);
#[repr(C)]
struct FcCharSet(c_void);
#[repr(C)]
struct FcRange(c_void);

#[repr(C)]
struct FcFontSet {
    nfont: c_int,
    sfont: c_int,
    fonts: *mut *mut FcPattern,
}

type FcBool = c_int;
type FcResult = c_int;

const FC_RESULT_MATCH: FcResult = 0;
const FC_RESULT_TYPE_MISMATCH: FcResult = 2;
const FC_MATCH_PATTERN: c_int = 0;
const FC_SET_SYSTEM: c_int = 0;

const FC_FAMILY: &CStr = c"family";
const FC_FILE: &CStr = c"file";
const FC_INDEX: &CStr = c"index";
const FC_WEIGHT: &CStr = c"weight";
const FC_SLANT: &CStr = c"slant";
const FC_SPACING: &CStr = c"spacing";
const FC_CHARSET: &CStr = c"charset";
const FC_LANG: &CStr = c"lang";
const FC_FONTFORMAT: &CStr = c"fontformat";
const FC_CAPABILITY: &CStr = c"capability";

struct FcLib {
    init_load_config: unsafe extern "C" fn() -> *mut FcConfig,
    config_build_fonts: unsafe extern "C" fn(*mut FcConfig) -> FcBool,
    config_destroy: unsafe extern "C" fn(*mut FcConfig),
    config_get_fonts: unsafe extern "C" fn(*mut FcConfig, c_int) -> *mut FcFontSet,
    config_substitute: unsafe extern "C" fn(*mut FcConfig, *mut FcPattern, c_int) -> FcBool,
    default_substitute: unsafe extern "C" fn(*mut FcPattern),
    font_render_prepare:
        unsafe extern "C" fn(*mut FcConfig, *mut FcPattern, *mut FcPattern) -> *mut FcPattern,
    font_sort: unsafe extern "C" fn(
        *mut FcConfig,
        *mut FcPattern,
        FcBool,
        *mut *mut FcCharSet,
        *mut FcResult,
    ) -> *mut FcFontSet,
    font_set_destroy: unsafe extern "C" fn(*mut FcFontSet),
    pattern_create: unsafe extern "C" fn() -> *mut FcPattern,
    pattern_destroy: unsafe extern "C" fn(*mut FcPattern),
    pattern_add_string: unsafe extern "C" fn(*mut FcPattern, *const c_char, *const u8) -> FcBool,
    pattern_add_charset:
        unsafe extern "C" fn(*mut FcPattern, *const c_char, *const FcCharSet) -> FcBool,
    pattern_add_langset:
        unsafe extern "C" fn(*mut FcPattern, *const c_char, *const FcLangSet) -> FcBool,
    pattern_get_string:
        unsafe extern "C" fn(*const FcPattern, *const c_char, c_int, *mut *const u8) -> FcResult,
    pattern_get_integer:
        unsafe extern "C" fn(*const FcPattern, *const c_char, c_int, *mut c_int) -> FcResult,
    pattern_get_range: Option<
        unsafe extern "C" fn(*const FcPattern, *const c_char, c_int, *mut *mut FcRange) -> FcResult,
    >,
    range_get_double:
        Option<unsafe extern "C" fn(*const FcRange, *mut c_double, *mut c_double) -> FcBool>,
    lang_set_create: unsafe extern "C" fn() -> *mut FcLangSet,
    lang_set_destroy: unsafe extern "C" fn(*mut FcLangSet),
    lang_set_add: unsafe extern "C" fn(*mut FcLangSet, *const u8) -> FcBool,
    char_set_create: unsafe extern "C" fn() -> *mut FcCharSet,
    char_set_destroy: unsafe extern "C" fn(*mut FcCharSet),
    char_set_add_char: unsafe extern "C" fn(*mut FcCharSet, u32) -> FcBool,
}

// SAFETY: Function pointers loaded from a process-lifetime dlopened shared library are immutable
// and safe to share across threads.
// SAFETY: Valid dlopened libfontconfig handle and live non-null Fc* pointers.
unsafe impl Send for FcLib {}
// SAFETY: Valid dlopened libfontconfig handle and live non-null Fc* pointers.
unsafe impl Sync for FcLib {}

unsafe fn load_sym<T: Copy>(handle: *mut c_void, name: &CStr) -> Option<T> {
    // SAFETY: Caller guarantees `handle` is a valid `dlopen` handle and `T` matches the C ABI
    // function pointer signature of `name`.
    // SAFETY: Valid dlopened libfontconfig handle and live non-null Fc* pointers.
    let sym = unsafe { libc::dlsym(handle, name.as_ptr()) };
    if sym.is_null() {
        return None;
    }
    // SAFETY: `T` is a C function pointer type of identical size to `*mut c_void`.
    Some(unsafe { std::mem::transmute_copy(&sym) })
}

fn fc_lib() -> Option<&'static FcLib> {
    static LIB: OnceLock<Option<FcLib>> = OnceLock::new();
    LIB.get_or_init(|| {
        // SAFETY: `dlopen` with NUL-terminated static sonames; kept open for process lifetime.
        let handle = unsafe {
            let h = libc::dlopen(c"libfontconfig.so.1".as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL);
            if h.is_null() {
                libc::dlopen(c"libfontconfig.so".as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL)
            } else {
                h
            }
        };
        if handle.is_null() {
            return None;
        }
        // SAFETY: Every symbol signature matches `<fontconfig/fontconfig.h>`.
        let loaded = (|| unsafe {
            Some(FcLib {
                init_load_config: load_sym(handle, c"FcInitLoadConfig")?,
                config_build_fonts: load_sym(handle, c"FcConfigBuildFonts")?,
                config_destroy: load_sym(handle, c"FcConfigDestroy")?,
                config_get_fonts: load_sym(handle, c"FcConfigGetFonts")?,
                config_substitute: load_sym(handle, c"FcConfigSubstitute")?,
                default_substitute: load_sym(handle, c"FcDefaultSubstitute")?,
                font_render_prepare: load_sym(handle, c"FcFontRenderPrepare")?,
                font_sort: load_sym(handle, c"FcFontSort")?,
                font_set_destroy: load_sym(handle, c"FcFontSetDestroy")?,
                pattern_create: load_sym(handle, c"FcPatternCreate")?,
                pattern_destroy: load_sym(handle, c"FcPatternDestroy")?,
                pattern_add_string: load_sym(handle, c"FcPatternAddString")?,
                pattern_add_charset: load_sym(handle, c"FcPatternAddCharSet")?,
                pattern_add_langset: load_sym(handle, c"FcPatternAddLangSet")?,
                pattern_get_string: load_sym(handle, c"FcPatternGetString")?,
                pattern_get_integer: load_sym(handle, c"FcPatternGetInteger")?,
                pattern_get_range: load_sym(handle, c"FcPatternGetRange"),
                range_get_double: load_sym(handle, c"FcRangeGetDouble"),
                lang_set_create: load_sym(handle, c"FcLangSetCreate")?,
                lang_set_destroy: load_sym(handle, c"FcLangSetDestroy")?,
                lang_set_add: load_sym(handle, c"FcLangSetAdd")?,
                char_set_create: load_sym(handle, c"FcCharSetCreate")?,
                char_set_destroy: load_sym(handle, c"FcCharSetDestroy")?,
                char_set_add_char: load_sym(handle, c"FcCharSetAddChar")?,
            })
        })();
        if loaded.is_none() {
            // SAFETY: `handle` is a live non-null handle returned by `dlopen` and no symbol
            // pointers were retained.
            unsafe { libc::dlclose(handle) };
        }
        loaded
    })
    .as_ref()
}

struct PatternGuard {
    lib: &'static FcLib,
    ptr: NonNull<FcPattern>,
}

impl PatternGuard {
    fn new(lib: &'static FcLib) -> Option<Self> {
        // SAFETY: Valid dlopened libfontconfig handle and live non-null Fc* pointers.
        let ptr = NonNull::new(unsafe { (lib.pattern_create)() })?;
        Some(Self { lib, ptr })
    }

    fn from_owned(lib: &'static FcLib, raw: *mut FcPattern) -> Option<Self> {
        Some(Self { lib, ptr: NonNull::new(raw)? })
    }

    fn add_string(&mut self, key: &CStr, val: &CStr) {
        // SAFETY: Valid dlopened libfontconfig handle and live non-null Fc* pointers.
        unsafe {
            (self.lib.pattern_add_string)(
                self.ptr.as_ptr(),
                key.as_ptr(),
                val.as_ptr().cast::<u8>(),
            );
        }
    }

    fn add_charset(&mut self, cs: &CharSetGuard) {
        // SAFETY: Valid dlopened libfontconfig handle and live non-null Fc* pointers.
        unsafe {
            (self.lib.pattern_add_charset)(self.ptr.as_ptr(), FC_CHARSET.as_ptr(), cs.ptr.as_ptr());
        }
    }

    fn add_langset(&mut self, ls: &LangSetGuard) {
        // SAFETY: Valid dlopened libfontconfig handle and live non-null Fc* pointers.
        unsafe {
            (self.lib.pattern_add_langset)(self.ptr.as_ptr(), FC_LANG.as_ptr(), ls.ptr.as_ptr());
        }
    }
}

impl Drop for PatternGuard {
    fn drop(&mut self) {
        // SAFETY: Valid dlopened libfontconfig handle and live non-null Fc* pointers.
        unsafe { (self.lib.pattern_destroy)(self.ptr.as_ptr()) };
    }
}

struct FontSetGuard {
    lib: &'static FcLib,
    ptr: NonNull<FcFontSet>,
}

impl Drop for FontSetGuard {
    fn drop(&mut self) {
        // SAFETY: Valid dlopened libfontconfig handle and live non-null Fc* pointers.
        unsafe { (self.lib.font_set_destroy)(self.ptr.as_ptr()) };
    }
}

struct LangSetGuard {
    lib: &'static FcLib,
    ptr: NonNull<FcLangSet>,
}

impl LangSetGuard {
    fn new(lib: &'static FcLib, locale: &str) -> Option<Self> {
        let cstr = CString::new(locale).ok()?;
        // SAFETY: Valid dlopened libfontconfig handle and live non-null Fc* pointers.
        let ptr = NonNull::new(unsafe { (lib.lang_set_create)() })?;
        // SAFETY: Valid dlopened libfontconfig handle and live non-null Fc* pointers.
        unsafe {
            (lib.lang_set_add)(ptr.as_ptr(), cstr.as_ptr().cast::<u8>());
        }
        Some(Self { lib, ptr })
    }
}

impl Drop for LangSetGuard {
    fn drop(&mut self) {
        // SAFETY: Valid dlopened libfontconfig handle and live non-null Fc* pointers.
        unsafe { (self.lib.lang_set_destroy)(self.ptr.as_ptr()) };
    }
}

struct CharSetGuard {
    lib: &'static FcLib,
    ptr: NonNull<FcCharSet>,
}

impl CharSetGuard {
    fn from_sample(lib: &'static FcLib, sample: &str) -> Option<Self> {
        // SAFETY: Valid dlopened libfontconfig handle and live non-null Fc* pointers.
        let ptr = NonNull::new(unsafe { (lib.char_set_create)() })?;
        for ch in sample.chars() {
            // SAFETY: Valid dlopened libfontconfig handle and live non-null Fc* pointers.
            unsafe {
                (lib.char_set_add_char)(ptr.as_ptr(), ch as c_uint);
            }
        }
        Some(Self { lib, ptr })
    }
}

impl Drop for CharSetGuard {
    fn drop(&mut self) {
        // SAFETY: Valid dlopened libfontconfig handle and live non-null Fc* pointers.
        unsafe { (self.lib.char_set_destroy)(self.ptr.as_ptr()) };
    }
}

unsafe fn pat_get_cstr<'a>(lib: &'static FcLib, pat: *const FcPattern, key: &CStr, idx: c_int) -> Option<&'a CStr> {
    let mut raw: *const u8 = std::ptr::null();
    // SAFETY: Valid dlopened libfontconfig handle and live non-null Fc* pointers.
    let res = unsafe { (lib.pattern_get_string)(pat, key.as_ptr(), idx, &raw mut raw) };
    if res != FC_RESULT_MATCH || raw.is_null() {
        return None;
    }
    // SAFETY: Valid dlopened libfontconfig handle and live non-null Fc* pointers.
    Some(unsafe { CStr::from_ptr(raw.cast::<c_char>()) })
}

unsafe fn pat_get_int(lib: &'static FcLib, pat: *const FcPattern, key: &CStr, idx: c_int) -> Result<c_int, FcResult> {
    let mut val: c_int = 0;
    // SAFETY: Valid dlopened libfontconfig handle and live non-null Fc* pointers.
    let res = unsafe { (lib.pattern_get_integer)(pat, key.as_ptr(), idx, &raw mut val) };
    if res == FC_RESULT_MATCH { Ok(val) } else { Err(res) }
}

unsafe fn pat_get_weight_range(lib: &'static FcLib, pat: *const FcPattern) -> Option<(f32, f32)> {
    let get_range = lib.pattern_get_range?;
    let get_double = lib.range_get_double?;
    let mut range: *mut FcRange = std::ptr::null_mut();
    // SAFETY: Valid dlopened libfontconfig handle and live non-null Fc* pointers.
    let res = unsafe { get_range(pat, FC_WEIGHT.as_ptr(), 0, &raw mut range) };
    if res != FC_RESULT_MATCH || range.is_null() {
        return None;
    }
    let (mut begin, mut end) = (0.0f64, 0.0f64);
    // SAFETY: Valid dlopened libfontconfig handle and live non-null Fc* pointers.
    let ok = unsafe { get_double(range, &raw mut begin, &raw mut end) };
    if ok == 0 {
        return None;
    }
    Some((fc_weight_to_css(begin as f32), fc_weight_to_css(end as f32)))
}

/// Converts a Fontconfig `FC_WEIGHT` value (`0..=215`) to a CSS weight (`100..=1000`).
fn fc_weight_to_css(fc: f32) -> f32 {
    const KNOTS: [(f32, f32); 11] = [
        (0.0, 100.0),
        (40.0, 200.0),
        (50.0, 300.0),
        (55.0, 350.0),
        (75.0, 380.0),
        (80.0, 400.0),
        (100.0, 500.0),
        (180.0, 600.0),
        (200.0, 700.0),
        (205.0, 800.0),
        (210.0, 900.0),
    ];
    if fc <= KNOTS[0].0 {
        return KNOTS[0].1;
    }
    for win in KNOTS.windows(2) {
        let ((x0, y0), (x1, y1)) = (win[0], win[1]);
        if fc <= x1 {
            let t = (fc - x0) / (x1 - x0);
            return y0 + t * (y1 - y0);
        }
    }
    (900.0 + (fc - 210.0) * 10.0).min(1000.0)
}

struct FcFaceEntry {
    path: PathBuf,
    index: u32,
    weight: f32,
    weight_range: Option<(f32, f32)>,
    slant: i32,
    spacing: Option<i32>,
}

struct FcFamilyEntry {
    name: String,
    faces: Vec<FcFaceEntry>,
}

/// Process-wide loaded Fontconfig configuration + indexed system font catalog.
pub struct FontconfigSystem {
    lib: Option<&'static FcLib>,
    config: Option<NonNull<FcConfig>>,
    families: Vec<FcFamilyEntry>,
    by_lower: FxHashMap<String, usize>,
}

// SAFETY: `FontconfigSystem` is held behind `WarmSlot`'s `Mutex`, so all `FcConfig*` calls are
// strictly serialized.
// SAFETY: Valid dlopened libfontconfig handle and live non-null Fc* pointers.
unsafe impl Send for FontconfigSystem {}

impl Drop for FontconfigSystem {
    fn drop(&mut self) {
        if let (Some(lib), Some(cfg)) = (self.lib, self.config) {
            // SAFETY: Valid dlopened libfontconfig handle and live non-null Fc* pointers.
            unsafe { (lib.config_destroy)(cfg.as_ptr()) };
        }
    }
}

impl FontconfigSystem {
    pub fn load() -> Self {
        let Some(lib) = fc_lib() else {
            return Self::empty();
        };
        // SAFETY: Valid dlopened libfontconfig handle and live non-null Fc* pointers.
        let Some(config) = NonNull::new(unsafe { (lib.init_load_config)() }) else {
            return Self::empty();
        };
        // SAFETY: Valid dlopened libfontconfig handle and live non-null FcConfig pointer.
        let built = unsafe { (lib.config_build_fonts)(config.as_ptr()) };
        if built == 0 {
            // SAFETY: `config` was created by `FcInitLoadConfig` and is owned by this call.
            unsafe { (lib.config_destroy)(config.as_ptr()) };
            return Self::empty();
        }
        // SAFETY: Valid dlopened libfontconfig handle and live non-null Fc* pointers.
        let font_set = unsafe { (lib.config_get_fonts)(config.as_ptr(), FC_SET_SYSTEM) };
        let mut families: Vec<FcFamilyEntry> = Vec::new();
        let mut by_lower: FxHashMap<String, usize> = FxHashMap::default();
        if !font_set.is_null() {
            // SAFETY: Valid dlopened libfontconfig handle and live non-null Fc* pointers.
            let nfont = unsafe { (*font_set).nfont }.max(0) as usize;
            // SAFETY: Valid dlopened libfontconfig handle and live non-null Fc* pointers.
            let fonts_ptr = unsafe { (*font_set).fonts };
            if !fonts_ptr.is_null() {
                for i in 0..nfont {
                    // SAFETY: Valid dlopened libfontconfig handle and live non-null Fc* pointers.
                    let pat = unsafe { *fonts_ptr.add(i) };
                    if pat.is_null() {
                        continue;
                    }
                    // SAFETY: Valid dlopened libfontconfig handle and live non-null Fc* pointers.
                    if let Some(fmt_cstr) = unsafe { pat_get_cstr(lib, pat, FC_FONTFORMAT, 0) } {
                        let fmt = fmt_cstr.to_bytes();
                        if fmt != b"TrueType" && fmt != b"CFF" {
                            continue;
                        }
                    }
                    // SAFETY: Valid dlopened libfontconfig handle and live non-null Fc* pointers.
                    let Some(file_cstr) = (unsafe { pat_get_cstr(lib, pat, FC_FILE, 0) }) else {
                        continue;
                    };
                    let path = PathBuf::from(OsStr::from_bytes(file_cstr.to_bytes()));
                    // SAFETY: Valid dlopened libfontconfig handle and live non-null Fc* pointers.
                    let index = unsafe { pat_get_int(lib, pat, FC_INDEX, 0) }
                        .ok()
                        .map_or(0, fc_face_index);
                    // SAFETY: Valid dlopened libfontconfig handle and live non-null Fc* pointers.
                    let slant = unsafe { pat_get_int(lib, pat, FC_SLANT, 0) }.unwrap_or(0);
                    // SAFETY: Valid dlopened libfontconfig handle and live non-null Fc* pointers.
                    let spacing = unsafe { pat_get_int(lib, pat, FC_SPACING, 0) }.ok();
                    // SAFETY: Valid dlopened libfontconfig handle and live non-null Fc* pointers.
                    let (weight, weight_range) = match unsafe { pat_get_int(lib, pat, FC_WEIGHT, 0) }
                    {
                        Ok(w) => (fc_weight_to_css(w as f32), None),
                        Err(FC_RESULT_TYPE_MISMATCH) => {
                            // SAFETY: Valid dlopened libfontconfig handle and live non-null Fc* pointers.
                            let r = unsafe { pat_get_weight_range(lib, pat) };
                            (r.map_or(400.0, |(min, _)| min), r)
                        }
                        Err(_) => (400.0, None),
                    };
                    // SAFETY: Valid dlopened libfontconfig handle and live non-null Fc* pointers.
                    let Some(primary_cstr) = (unsafe { pat_get_cstr(lib, pat, FC_FAMILY, 0) })
                    else {
                        continue;
                    };
                    let primary = primary_cstr.to_string_lossy();
                    let fam_idx = match with_lowercase(&primary, |l| by_lower.get(l).copied()) {
                        Some(idx) => idx,
                        None => {
                            let idx = families.len();
                            by_lower.insert(to_lowercase_owned(&primary), idx);
                            families.push(FcFamilyEntry {
                                name: primary.into_owned(),
                                faces: Vec::new(),
                            });
                            idx
                        }
                    };
                    let mut name_i = 1;
                    while let Some(alias_cstr) =
                        // SAFETY: Valid dlopened libfontconfig handle and live non-null Fc* pointers.
                        unsafe { pat_get_cstr(lib, pat, FC_FAMILY, name_i) }
                    {
                        let alias = alias_cstr.to_string_lossy();
                        let key = to_lowercase_owned(&alias);
                        by_lower.entry(key).or_insert(fam_idx);
                        name_i += 1;
                    }
                    families[fam_idx].faces.push(FcFaceEntry {
                        path,
                        index,
                        weight,
                        weight_range,
                        slant,
                        spacing,
                    });
                }
            }
        }
        Self { lib: Some(lib), config: Some(config), families, by_lower }
    }

    fn empty() -> Self {
        Self { lib: None, config: None, families: Vec::new(), by_lower: FxHashMap::default() }
    }

    pub fn estimated_heap_bytes(&self) -> usize {
        self.families.len() * 512
    }

    fn lookup_family_idx(&self, name: &str) -> Option<usize> {
        with_lowercase(name, |lower| self.by_lower.get(lower).copied())
    }

    fn unique_paths(entry: &FcFamilyEntry) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for face in &entry.faces {
            if !out.contains(&face.path) {
                out.push(face.path.clone());
            }
        }
        out
    }

    pub fn family_files(&self, name: &str) -> Vec<PathBuf> {
        self.lookup_family_idx(name)
            .map_or_else(Vec::new, |idx| Self::unique_paths(&self.families[idx]))
    }

    pub fn default_face(&self, name: &str) -> Option<(PathBuf, u32)> {
        let idx = self.lookup_family_idx(name)?;
        let faces = &self.families[idx].faces;
        let best = faces.iter().min_by_key(|f| {
            let slant_rank: u8 = if f.slant == 0 { 0 } else { 1 };
            let weight_dist = ((f.weight - 400.0).abs() * 10.0) as u32;
            (slant_rank, weight_dist, f.index)
        })?;
        Some((best.path.clone(), best.index))
    }

    pub fn installed_families(&self) -> Vec<super::installed::RawFamily> {
        let mut out = Vec::with_capacity(self.families.len());
        for fam in &self.families {
            if fam.name.is_empty() || fam.name.starts_with('.') {
                continue;
            }
            let mut weights = Vec::with_capacity(fam.faces.len());
            for face in &fam.faces {
                weights.push(super::installed::clamp_weight(face.weight));
                if let Some((min, max)) = face.weight_range {
                    super::installed::push_weight_range(&mut weights, min, max);
                }
            }
            let default_face = fam.faces.iter().min_by_key(|f| {
                (u8::from(f.slant != 0), ((f.weight - 400.0).abs() * 10.0) as u32)
            });
            let monospace = default_face.is_some_and(|f| match f.spacing {
                Some(sp) => sp >= 100,
                None => std::fs::File::open(&f.path)
                    .ok()
                    .is_some_and(|mut file| super::installed::reader_is_monospace(&mut file, f.index)),
            });
            out.push(super::installed::RawFamily { name: fam.name.clone(), monospace, weights });
        }
        out
    }

    fn for_each_sorted_family(
        &self,
        pat: &mut PatternGuard,
        mut visit: impl FnMut(&'static FcLib, *const FcPattern, Option<usize>) -> bool,
    ) {
        let (Some(lib), Some(config)) = (self.lib, self.config) else {
            return;
        };
        // SAFETY: `config` and `pat.ptr` are live non-null handles from `lib`.
        unsafe {
            (lib.config_substitute)(config.as_ptr(), pat.ptr.as_ptr(), FC_MATCH_PATTERN);
            (lib.default_substitute)(pat.ptr.as_ptr());
        }
        let mut result: FcResult = 0;
        // SAFETY: `config` and `pat.ptr` are live non-null handles; `csp` may be null per docs.
        let raw_set = unsafe {
            (lib.font_sort)(
                config.as_ptr(),
                pat.ptr.as_ptr(),
                1,
                std::ptr::null_mut(),
                &raw mut result,
            )
        };
        let Some(set_ptr) = NonNull::new(raw_set) else {
            return;
        };
        let _set = FontSetGuard { lib, ptr: set_ptr };
        if result != FC_RESULT_MATCH {
            return;
        }
        // SAFETY: `set_ptr` points to a live `FcFontSet` owned by `_set`.
        let (nfont, fonts_ptr) = unsafe {
            ((*set_ptr.as_ptr()).nfont.max(0) as usize, (*set_ptr.as_ptr()).fonts)
        };
        if fonts_ptr.is_null() {
            return;
        }
        for i in 0..nfont {
            // SAFETY: `i < nfont` and `fonts_ptr` holds `nfont` pattern pointers owned by `_set`.
            let font_pat = unsafe { *fonts_ptr.add(i) };
            if font_pat.is_null() {
                continue;
            }
            // SAFETY: `config`, `pat.ptr`, and `font_pat` are live and non-null.
            let prepared = unsafe {
                (lib.font_render_prepare)(config.as_ptr(), pat.ptr.as_ptr(), font_pat)
            };
            let Some(prep) = PatternGuard::from_owned(lib, prepared) else {
                continue;
            };
            // SAFETY: `prep.ptr` is a live `FcPattern` owned by `prep`.
            let Some(name_cstr) = (unsafe { pat_get_cstr(lib, prep.ptr.as_ptr(), FC_FAMILY, 0) })
            else {
                continue;
            };
            let idx = self.lookup_family_idx(&name_cstr.to_string_lossy());
            if !visit(lib, prep.ptr.as_ptr(), idx) {
                break;
            }
        }
    }

    fn sort_generic_families(&self, generic_name: &CStr) -> Vec<usize> {
        let Some(lib) = self.lib else {
            return Vec::new();
        };
        let Some(mut pat) = PatternGuard::new(lib) else {
            return Vec::new();
        };
        pat.add_string(FC_FAMILY, generic_name);
        let mut out = Vec::new();
        self.for_each_sorted_family(&mut pat, |_, _, idx| {
            if let Some(idx) = idx
                && !out.contains(&idx)
            {
                out.push(idx);
            }
            true
        });
        out
    }

    pub fn monospace(&self) -> Option<(String, Vec<PathBuf>)> {
        let idx = *self.sort_generic_families(c"monospace").first()?;
        let fam = &self.families[idx];
        Some((fam.name.clone(), Self::unique_paths(fam)))
    }

    pub fn emoji(&self) -> Option<(String, Vec<PathBuf>)> {
        for idx in self.sort_generic_families(c"emoji") {
            let fam = &self.families[idx];
            let has_color = fam.faces.first().is_some_and(|f| {
                std::fs::File::open(&f.path).ok().is_some_and(|mut file| {
                    super::reader_has_color_table(&mut file, Some(f.index))
                })
            });
            if has_color {
                return Some((fam.name.clone(), Self::unique_paths(fam)));
            }
        }
        None
    }

    pub fn fallback_family_files(&self, script: Script, locale: Option<Language>) -> Vec<PathBuf> {
        let Some(lib) = self.lib else {
            return Vec::new();
        };
        let key = FallbackKey::new(script, locale.as_ref());
        let Some(mut pat) = PatternGuard::new(lib) else {
            return Vec::new();
        };
        let lang_guard = key.locale_str().and_then(|loc| LangSetGuard::new(lib, loc));
        let char_guard = script_sample(script).and_then(|s| CharSetGuard::from_sample(lib, s));
        if let Some(ref ls) = lang_guard {
            pat.add_langset(ls);
        }
        if let Some(ref cs) = char_guard {
            pat.add_charset(cs);
        }
        let required_tag = preferred_otlayout_tag(script);
        let mut candidates = Vec::new();
        self.for_each_sorted_family(&mut pat, |lib, prep, idx| {
            let has_otlayout = idx.is_some()
                && required_tag.is_some_and(|tag| {
                    // SAFETY: `prep` is a live `FcPattern` valid for the duration of this callback.
                    unsafe { pat_has_otlayout(lib, prep, tag) }
                });
            candidates.push((idx, has_otlayout));
            !(idx.is_some() && (required_tag.is_none() || has_otlayout))
        });
        select_fallback_candidate(candidates, required_tag.is_some())
            .map_or_else(Vec::new, |idx| Self::unique_paths(&self.families[idx]))
    }
}

/// Returns the preferred OpenType layout script tag for `script` when picking a fallback font.
#[inline]
fn preferred_otlayout_tag(script: Script) -> Option<&'static str> {
    match script.to_bytes() {
        [b'A', b'r', b'a', b'b'] => Some("arab"),
        _ => None,
    }
}

/// Returns `true` if `cap` (an `FC_CAPABILITY` string) contains `otlayout:<tag>` as an exact
/// whitespace-delimited token.
pub(crate) fn capability_has_otlayout(cap: &str, tag: &str) -> bool {
    !tag.is_empty() && cap.split_whitespace().any(|tok| tok.strip_prefix("otlayout:") == Some(tag))
}

/// Selects the best fallback family from Fontconfig-sorted `(family_idx, has_otlayout)` candidates
/// (`None` marks a family absent from `self.families`). Prefers the first present candidate with
/// `has_otlayout` when `prefer_otlayout` is `true`, falling back to the first present candidate.
pub(crate) fn select_fallback_candidate(
    candidates: impl IntoIterator<Item = (Option<usize>, bool)>,
    prefer_otlayout: bool,
) -> Option<usize> {
    let mut first_present: Option<usize> = None;
    for (family_idx, has_otlayout) in candidates {
        let Some(idx) = family_idx else {
            continue;
        };
        if !prefer_otlayout || has_otlayout {
            return Some(idx);
        }
        first_present.get_or_insert(idx);
    }
    first_present
}

unsafe fn pat_has_otlayout(lib: &'static FcLib, pat: *const FcPattern, tag: &str) -> bool {
    let mut idx: c_int = 0;
    while let Some(cap) =
        // SAFETY: Caller guarantees `pat` is a live non-null `FcPattern` and `lib` is live.
        unsafe { pat_get_cstr(lib, pat, FC_CAPABILITY, idx) }
    {
        if capability_has_otlayout(&cap.to_string_lossy(), tag) {
            return true;
        }
        let Some(next) = idx.checked_add(1) else {
            break;
        };
        idx = next;
    }
    false
}

/// Extracts the TrueType Collection face index from a Fontconfig/FreeType `FC_INDEX` integer.
/// FreeType packs named variable-font instance indices into bits `16..31`, leaving the TTC face
/// index strictly in the low 16 bits.
#[inline]
pub fn fc_face_index(raw: i32) -> u32 {
    if raw <= 0 { 0 } else { (raw as u32) & 0xFFFF }
}

pub fn script_sample(script: Script) -> Option<&'static str> {
    let bytes = script.to_bytes();
    SCRIPT_SAMPLES
        .binary_search_by_key(&bytes, |&(tag, _)| tag)
        .ok()
        .map(|i| SCRIPT_SAMPLES[i].1)
}

/// Complete 161-script ISO 15924 representative sample table (using ordinary letters for `Arab`
/// and `Hebr` instead of leading marks/cantillation so Fontconfig matches real text fonts).
pub const SCRIPT_SAMPLES: &[([u8; 4], &str)] = &[
    (*b"Adlm", "𞤀𞤁𞤂𞤃"), (*b"Aghb", "𐔰𐔱𐔲𐔳"), (*b"Ahom", "𑜀𑜁𑜂𑜃"), (*b"Arab", "ابتثجحخدذرزسشصضطظعغفقكلمنهوي"),
    (*b"Armi", "𐡀𐡁𐡂𐡃"), (*b"Armn", "ԱԲԳԴ"), (*b"Avst", "𐬀𐬁𐬂𐬃"), (*b"Bali", "\u{1b00}\u{1b01}\u{1b02}\u{1b03}ᬄᬅ"),
    (*b"Bamu", "ꚠꚡꚢꚣ"), (*b"Bass", "𖫐𖫑𖫒𖫓"), (*b"Batk", "ᯀᯁᯂᯃ"), (*b"Beng", "ঀ\u{981}ংঃঅআইঈ"),
    (*b"Bhks", "𑰀𑰁𑰂𑰃"), (*b"Bopo", "˪˫ㄅㄆㄇㄈ"), (*b"Brah", "𑀀\u{11001}𑀂𑀃𑀄𑀅"), (*b"Brai", "⠀⠁⠂⠃"),
    (*b"Bugi", "ᨀᨁᨂᨃ"), (*b"Buhd", "ᝀᝁᝂᝃ"), (*b"Cakm", "\u{11100}\u{11101}\u{11102}𑄃𑄄"), (*b"Cans", "᐀ᐁᐂᐃ"),
    (*b"Cari", "𐊠𐊡𐊢𐊣"), (*b"Cham", "ꨀꨁꨂꨃ"), (*b"Cher", "ᎠᎡᎢᎣ"), (*b"Chrs", "𐾰𐾱𐾲𐾳"),
    (*b"Copt", "ϢϣϤϥ"), (*b"Cpmn", "𒾐𒾑𒾒𒾓"), (*b"Cprt", "𐠀𐠁𐠂𐠃"), (*b"Cyrl", "ЀЁЂЃЄЅІЇ"),
    (*b"Deva", "\u{900}\u{901}\u{902}ःऄअआइ"), (*b"Diak", "𑤀𑤁𑤂𑤃"), (*b"Dogr", "𑠀𑠁𑠂𑠃"), (*b"Dsrt", "𐐀𐐁𐐂𐐃"),
    (*b"Dupl", "𛰀𛰁𛰂𛰃"), (*b"Egyp", "𓀀𓀁𓀂𓀃"), (*b"Elba", "𐔀𐔁𐔂𐔃"), (*b"Elym", "𐿠𐿡𐿢𐿣"),
    (*b"Ethi", "ሀሁሂሃሄህሆሇ"), (*b"Geor", "ႠႡႢႣႤႥႦႧ"), (*b"Glag", "ⰀⰁⰂⰃ"), (*b"Gong", "𑵠𑵡𑵢𑵣"),
    (*b"Gonm", "𑴀𑴁𑴂𑴃"), (*b"Goth", "𐌰𐌱𐌲𐌳"), (*b"Gran", "\u{11300}\u{11301}𑌂𑌃𑌅"), (*b"Grek", "ͰͱͲͳ͵Ͷͷͺ"),
    (*b"Gujr", "\u{a81}\u{a82}ઃઅઆઇ"), (*b"Guru", "\u{a01}\u{a02}ਃਅਆਇ"), (*b"Hang", "가"), (*b"Hani", "今"),
    (*b"Hano", "ᜠᜡᜢᜣ"), (*b"Hatr", "𐣠𐣡𐣢𐣣"), (*b"Hebr", "אבגדהוזחטיכלמנסעפצקרשת"), (*b"Hira", "ぁあぃいぅうぇえ"),
    (*b"Hluw", "𔐀𔐁𔐂𔐃"), (*b"Hmng", "𖬀𖬁𖬂𖬃"), (*b"Hmnp", "𞄀𞄁𞄂𞄃"), (*b"Hung", "𐲀𐲁𐲂𐲃"),
    (*b"Ital", "𐌀𐌁𐌂𐌃"), (*b"Java", "\u{a980}\u{a981}\u{a982}ꦃꦄ"), (*b"Kali", "꤀꤁꤂꤃"), (*b"Kana", "ァアィイゥウェエ"),
    (*b"Kawi", "\u{11f00}\u{11f01}𑼂𑼃𑼄"), (*b"Khar", "𐨀\u{10a01}\u{10a02}𐨐"), (*b"Khmr", "កខគឃងចឆជ"), (*b"Khoj", "𑈀𑈁𑈂𑈃"),
    (*b"Kits", "\u{16fe4}𘬀𘬁𘬂"), (*b"Knda", "ಀ\u{c81}ಂಃ಄ಅಆಇ"), (*b"Kthi", "\u{11080}\u{11081}𑂂𑂃"), (*b"Lana", "ᨠᨡᨢᨣ"),
    (*b"Laoo", "ກຂຄຆງຈຉຊ"), (*b"Latn", "abcdefgABCDEFG"), (*b"Lepc", "ᰀᰁᰂᰃ"), (*b"Limb", "ᤀᤁᤂᤃ"),
    (*b"Lina", "𐘀𐘁𐘂𐘃"), (*b"Linb", "𐀀𐀁𐀂𐀃"), (*b"Lisu", "ꓐꓑꓒꓓ"), (*b"Lyci", "𐊀𐊁𐊂𐊃"),
    (*b"Lydi", "𐤠𐤡𐤢𐤣"), (*b"Mahj", "𑅐𑅑𑅒𑅓"), (*b"Maka", "𑻠𑻡𑻢𑻣"), (*b"Mand", "ࡀࡁࡂࡃ"),
    (*b"Mani", "𐫀𐫁𐫂𐫃"), (*b"Marc", "𑱰𑱱𑱲𑱳"), (*b"Medf", "𖹀𖹁𖹂𖹃"), (*b"Mend", "𞠀𞠁𞠂𞠃"),
    (*b"Merc", "𐦠𐦡𐦢𐦣"), (*b"Mero", "𐦀𐦁𐦂𐦃"), (*b"Mlym", "\u{d00}\u{d01}ംഃഄഅആഇ"), (*b"Modi", "𑘀𑘁𑘂𑘃"),
    (*b"Mong", "᠀᠁᠄᠆᠐᠑᠒"), (*b"Mroo", "𖩀𖩁𖩂𖩃"), (*b"Mtei", "ꫠꫡꫢꫣ"), (*b"Mult", "𑊀𑊁𑊂𑊃"),
    (*b"Mymr", "ကခဂဃငစဆဇ"), (*b"Nagm", "𞓐𞓑𞓒𞓓"), (*b"Nand", "𑦠𑦡𑦢𑦣"), (*b"Narb", "𐪀𐪁𐪂𐪃"),
    (*b"Nbat", "𐢀𐢁𐢂𐢃"), (*b"Newa", "𑐀𑐁𑐂𑐃"), (*b"Nkoo", "߀߁߂߃"), (*b"Nshu", "𖿡𛅰𛅱𛅲"),
    (*b"Ogam", "\u{1680}ᚁᚂᚃ"), (*b"Olck", "᱐᱑᱒᱓"), (*b"Orkh", "𐰀𐰁𐰂𐰃"), (*b"Orya", "\u{b01}ଂଃଅଆଇ"),
    (*b"Osge", "𐒰𐒱𐒲𐒳"), (*b"Osma", "𐒀𐒁𐒂𐒃"), (*b"Ougr", "𐽰𐽱𐽲𐽳"), (*b"Palm", "𐡠𐡡𐡢𐡣"),
    (*b"Pauc", "𑫀𑫁𑫂𑫃"), (*b"Perm", "𐍐𐍑𐍒𐍓"), (*b"Phag", "ꡀꡁꡂꡃ"), (*b"Phli", "𐭠𐭡𐭢𐭣"),
    (*b"Phlp", "𐮀𐮁𐮂𐮃"), (*b"Phnx", "𐤀𐤁𐤂𐤃"), (*b"Plrd", "𖼀𖼁𖼂𖼃"), (*b"Prti", "𐭀𐭁𐭂𐭃"),
    (*b"Rjng", "ꤰꤱꤲꤳ"), (*b"Rohg", "𐴀𐴁𐴂𐴃"), (*b"Runr", "ᚠᚡᚢᚣ"), (*b"Samr", "ࠀࠁࠂࠃ"),
    (*b"Sarb", "𐩠𐩡𐩢𐩣"), (*b"Saur", "ꢀꢁꢂꢃ"), (*b"Sgnw", "𝠀𝠁𝠂𝠃"), (*b"Shaw", "𐑐𐑑𐑒𐑓"),
    (*b"Shrd", "\u{11180}\u{11181}𑆂𑆃"), (*b"Sidd", "𑖀𑖁𑖂𑖃"), (*b"Sind", "𑊰𑊱𑊲𑊳"), (*b"Sinh", "\u{d81}ංඃඅආඇ"),
    (*b"Sogd", "𐼰𐼱𐼲𐼳"), (*b"Sogo", "𐼀𐼁𐼂𐼃"), (*b"Sora", "𑃐𑃑𑃒𑃓"), (*b"Soyo", "𑩐\u{11a51}\u{11a52}𑩗"),
    (*b"Sund", "\u{1b80}\u{1b81}ᮂᮃ"), (*b"Sylo", "ꠀꠁ\u{a802}ꠃ"), (*b"Syrc", "܀܁܂܃ܐ"), (*b"Tagb", "ᝠᝡᝢᝣ"),
    (*b"Takr", "𑚀𑚁𑚂𑚃"), (*b"Tale", "ᥐᥑᥒᥓ"), (*b"Talu", "ᦀᦁᦂᦃ"), (*b"Taml", "\u{b82}ஃஅஆஇஈ"),
    (*b"Tang", "𖿠𗀀𗀁𗀂"), (*b"Tavt", "ꪀꪁꪂꪃ"), (*b"Telu", "\u{c00}ఁంఃఅఆ"), (*b"Tfng", "ⴰⴱⴲⴳ"),
    (*b"Tglg", "ᜀᜁᜂᜃ"), (*b"Thaa", "ހށނރ"), (*b"Thai", "กขฃคฅฆงจ"), (*b"Tibt", "ༀ༁༂༃༄༅༆༇"),
    (*b"Tirh", "𑒀𑒁𑒂𑒃"), (*b"Tnsa", "𖩰𖩱𖩲𖩳"), (*b"Toto", "𞊐𞊑𞊒𞊓"), (*b"Ugar", "𐎀𐎁𐎂𐎃"),
    (*b"Vaii", "ꔀꔁꔂꔃ"), (*b"Vith", "𐕰𐕱𐕲𐕳"), (*b"Wara", "𑢠𑢡𑢢𑢣"), (*b"Wcho", "𞋀𞋁𞋂𞋃"),
    (*b"Xpeo", "𐎠𐎡𐎢𐎣"), (*b"Xsux", "𒀀𒀁𒀂𒀃"), (*b"Yezi", "𐺀𐺁𐺂𐺃"), (*b"Yiii", "ꀀꀁꀂꀃ"),
    (*b"Zanb", "𑨀\u{11a01}\u{11a02}𑨋"),
];