//! Lazy, bounded per-character `FC_CHARSET` fallback lookup over fontconfig's in-memory catalog.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;

use super::{
    CharSetGuard, FALLBACK_SORT_TRIM, FC_FAMILY, FC_FILE, FC_FONTFORMAT, FC_MATCH_PATTERN,
    FC_RESULT_MATCH, FC_SET_SYSTEM, FcConfig, FcLib, FcPattern, FcResult, FontSetGuard,
    FontconfigSystem, LangSetGuard, PatternGuard, pat_charset_overlap, pat_get_cstr,
};

/// Maximum font files returned for a single per-character fallback family so a rare glyph in a
/// large static family cannot map dozens of unrelated width/weight files.
pub(crate) const MAX_CHAR_FALLBACK_FILES: usize = 16;

/// Maximum `FcFontSort` calls performed in a single [`FontconfigSystem::char_fallback_family_files`]
/// batch. Characters covered by an already-selected family (including the script fallback) or
/// absent from every installed font do not consume this budget.
pub(crate) const MAX_CHAR_SORTS_PER_CALL: usize = 32;

/// Returns up to `limit` unique paths from `family_paths`, placing `matched` first when it belongs
/// to `family_paths` so the exact face covering the queried character is never truncated away.
pub(crate) fn prioritize_family_paths(
    family_paths: &[PathBuf],
    matched: Option<&Path>,
    limit: usize,
) -> Vec<PathBuf> {
    if limit == 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(family_paths.len().min(limit));
    if let Some(m) = matched {
        let preferred = family_paths
            .iter()
            .find(|p| p.as_path() == m)
            .or_else(|| {
                let id = super::super::loaded_files::file_identity(m)?;
                family_paths
                    .iter()
                    .find(|p| super::super::loaded_files::file_identity(p) == Some(id))
            });
        if let Some(p) = preferred {
            out.push(p.clone());
        }
    }
    for path in family_paths {
        if out.len() >= limit {
            break;
        }
        if !out.contains(path) {
            out.push(path.clone());
        }
    }
    out
}

fn charset_from_chars(
    lib: &'static FcLib,
    chars: impl IntoIterator<Item = char>,
) -> Option<CharSetGuard> {
    // SAFETY: `lib` is a live dlopened libfontconfig handle; `FcCharSetCreate` returns an owned
    // pointer or null on allocation failure.
    let ptr = NonNull::new(unsafe { (lib.char_set_create)() })?;
    let guard = CharSetGuard { lib, ptr };
    for ch in chars {
        // SAFETY: `guard.ptr` is a live non-null `FcCharSet` owned by `guard`.
        unsafe {
            (lib.char_set_add_char)(guard.ptr.as_ptr(), ch as u32);
        }
    }
    Some(guard)
}

/// Returns `true` when `pat` has no `FC_FONTFORMAT` or names an SFNT outline format (`TrueType` or
/// `CFF`), matching [`FontconfigSystem::load`].
///
/// # Safety
/// `pat` must be a live, non-null `FcPattern` belonging to `lib`.
unsafe fn pat_is_supported_format(lib: &'static FcLib, pat: *const FcPattern) -> bool {
    // SAFETY: Caller guarantees `pat` is a live non-null `FcPattern` and `lib` is live.
    let Some(fmt_cstr) = (unsafe { pat_get_cstr(lib, pat, FC_FONTFORMAT, 0) }) else {
        return true;
    };
    let fmt = fmt_cstr.to_bytes();
    fmt == b"TrueType" || fmt == b"CFF"
}

impl FontconfigSystem {
    /// Resolves per-character fallback font files for `chars` using fontconfig's in-memory
    /// `FC_CHARSET` tables and `FcFontSort`, without reading or scanning font files on disk.
    ///
    /// `already_selected` holds file paths already chosen for the same request (such as the
    /// script-level fallback). Returns `(ch, paths)` for every character that was decisively
    /// resolved, including `(ch, Vec::new())` when no installed `TrueType`/`CFF` font covers `ch`.
    /// Characters skipped after hitting [`MAX_CHAR_SORTS_PER_CALL`] are omitted so callers do not
    /// negatively cache them as missing.
    pub fn char_fallback_family_files(
        &self,
        chars: &[char],
        already_selected: &[PathBuf],
        locale: Option<&str>,
    ) -> Vec<(char, Vec<PathBuf>)> {
        if chars.is_empty() {
            return Vec::new();
        }
        let (Some(lib), Some(config)) = (self.lib, self.config) else {
            return chars.iter().map(|&ch| (ch, Vec::new())).collect();
        };
        let Some(batch_cs) = charset_from_chars(lib, chars.iter().copied()) else {
            return Vec::new();
        };
        // SAFETY: `config` is a live non-null `FcConfig` owned by `self`; `FcConfigGetFonts`
        // returns a borrowed `FcFontSet` owned by `config` (must not be destroyed).
        let font_set = unsafe { (lib.config_get_fonts)(config.as_ptr(), FC_SET_SYSTEM) };
        if font_set.is_null() {
            return chars.iter().map(|&ch| (ch, Vec::new())).collect();
        }
        // SAFETY: `font_set` is a live non-null `FcFontSet` borrowed from `config`.
        let (nfont, fonts_ptr) =
            unsafe { ((*font_set).nfont.max(0) as usize, (*font_set).fonts) };
        if fonts_ptr.is_null() || nfont == 0 {
            return chars.iter().map(|&ch| (ch, Vec::new())).collect();
        }

        // One pass over fontconfig's in-memory system font set isolates only supported faces that
        // cover at least one queried character, separating faces already in `already_selected`.
        let mut selected_groups: Vec<Vec<PathBuf>> = Vec::new();
        let mut selected_pats: Vec<(*const FcPattern, usize)> = Vec::new();
        let mut candidate_pats: Vec<*const FcPattern> = Vec::new();
        for i in 0..nfont {
            // SAFETY: `i < nfont` and `fonts_ptr` holds `nfont` pointers borrowed from `config`.
            let pat = unsafe { *fonts_ptr.add(i) };
            if pat.is_null() {
                continue;
            }
            let pat = pat.cast_const();
            // SAFETY: `pat` is a live non-null `FcPattern` borrowed from `config`.
            if !unsafe { pat_is_supported_format(lib, pat) } {
                continue;
            }
            // SAFETY: `pat` and `batch_cs.ptr` are live non-null handles.
            if unsafe { pat_charset_overlap(lib, pat, &batch_cs) } == 0 {
                continue;
            }
            // SAFETY: `pat` is a live non-null `FcPattern` borrowed from `config`.
            let Some(file_cstr) = (unsafe { pat_get_cstr(lib, pat, FC_FILE, 0) }) else {
                continue;
            };
            let file_path = Path::new(OsStr::from_bytes(file_cstr.to_bytes()));
            if already_selected.iter().any(|p| p.as_path() == file_path) {
                // SAFETY: `pat` is a live non-null `FcPattern` borrowed from `config`.
                if let Some(paths) = unsafe { self.paths_for_pattern(lib, pat, Some(file_path)) } {
                    let group = selected_groups.len();
                    selected_groups.push(paths);
                    selected_pats.push((pat, group));
                }
            } else {
                candidate_pats.push(pat);
            }
        }

        if selected_pats.is_empty() && candidate_pats.is_empty() {
            return chars.iter().map(|&ch| (ch, Vec::new())).collect();
        }

        let lang_guard = locale.and_then(|loc| LangSetGuard::new(lib, loc));
        let mut resolved = Vec::with_capacity(chars.len());
        let mut sorts = 0usize;
        for &ch in chars {
            let Some(ch_cs) = charset_from_chars(lib, std::iter::once(ch)) else {
                continue;
            };
            if let Some(&(_, group)) = selected_pats.iter().find(|&&(pat, _)| {
                // SAFETY: `pat` is borrowed from `config` (alive for `&self`) and `ch_cs` is live.
                unsafe { pat_charset_overlap(lib, pat, &ch_cs) > 0 }
            }) {
                resolved.push((ch, selected_groups[group].clone()));
                continue;
            }
            let any_candidate = candidate_pats.iter().any(|&pat| {
                // SAFETY: `pat` is borrowed from `config` (alive for `&self`) and `ch_cs` is live.
                unsafe { pat_charset_overlap(lib, pat, &ch_cs) > 0 }
            });
            if !any_candidate {
                resolved.push((ch, Vec::new()));
                continue;
            }
            if sorts >= MAX_CHAR_SORTS_PER_CALL {
                continue;
            }
            sorts += 1;
            // SAFETY: `config` is a live non-null `FcConfig` owned by `self`.
            let paths = unsafe {
                self.sort_first_covering_family(lib, config, &ch_cs, lang_guard.as_ref())
            };
            if !paths.is_empty() {
                // Reuse the newly selected family for later characters in the same batch (such as
                // paired punctuation) without issuing another `FcFontSort`.
                let group = selected_groups.len();
                for &pat in &candidate_pats {
                    // SAFETY: `pat` is a live non-null `FcPattern` borrowed from `config`.
                    if let Some(file_cstr) = unsafe { pat_get_cstr(lib, pat, FC_FILE, 0) } {
                        let file_path = Path::new(OsStr::from_bytes(file_cstr.to_bytes()));
                        if paths.iter().any(|p| p.as_path() == file_path) {
                            selected_pats.push((pat, group));
                        }
                    }
                }
                selected_groups.push(paths.clone());
            }
            resolved.push((ch, paths));
        }
        resolved
    }

    /// # Safety
    /// `config` must be a live `FcConfig` belonging to `lib`.
    unsafe fn sort_first_covering_family(
        &self,
        lib: &'static FcLib,
        config: NonNull<FcConfig>,
        ch_cs: &CharSetGuard,
        lang_guard: Option<&LangSetGuard>,
    ) -> Vec<PathBuf> {
        let Some(mut pat) = PatternGuard::new(lib) else {
            return Vec::new();
        };
        if let Some(ls) = lang_guard {
            pat.add_langset(ls);
        }
        pat.add_charset(ch_cs);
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
                FALLBACK_SORT_TRIM,
                std::ptr::null_mut(),
                &raw mut result,
            )
        };
        let Some(set_ptr) = NonNull::new(raw_set) else {
            return Vec::new();
        };
        let _set = FontSetGuard { lib, ptr: set_ptr };
        if result != FC_RESULT_MATCH {
            return Vec::new();
        }
        // SAFETY: `set_ptr` points to a live `FcFontSet` owned by `_set`.
        let (nfont, fonts_ptr) =
            unsafe { ((*set_ptr.as_ptr()).nfont.max(0) as usize, (*set_ptr.as_ptr()).fonts) };
        if fonts_ptr.is_null() {
            return Vec::new();
        }
        for i in 0..nfont {
            // SAFETY: `i < nfont` and `fonts_ptr` holds `nfont` pattern pointers owned by `_set`.
            let font_pat = unsafe { *fonts_ptr.add(i) };
            if font_pat.is_null() {
                continue;
            }
            let font_pat = font_pat.cast_const();
            // Inspect the raw font pattern's `FC_CHARSET` so non-covering fonts are skipped with
            // zero allocations and cannot inherit the query charset via `FcFontRenderPrepare`.
            // SAFETY: `font_pat` and `ch_cs.ptr` are live non-null handles.
            if unsafe { pat_charset_overlap(lib, font_pat, ch_cs) } == 0 {
                continue;
            }
            // SAFETY: `font_pat` is a live non-null `FcPattern` owned by `_set`.
            if !unsafe { pat_is_supported_format(lib, font_pat) } {
                continue;
            }
            // SAFETY: `font_pat` is a live non-null `FcPattern` owned by `_set`.
            let matched_path = unsafe { pat_get_cstr(lib, font_pat, FC_FILE, 0) }
                .map(|c| Path::new(OsStr::from_bytes(c.to_bytes())));
            // SAFETY: `font_pat` is a live non-null `FcPattern` owned by `_set`.
            if let Some(paths) = unsafe { self.paths_for_pattern(lib, font_pat, matched_path) } {
                return paths;
            }
        }
        Vec::new()
    }

    /// # Safety
    /// `pat` must be a live, non-null `FcPattern` belonging to `lib`.
    unsafe fn paths_for_pattern(
        &self,
        lib: &'static FcLib,
        pat: *const FcPattern,
        matched_path: Option<&Path>,
    ) -> Option<Vec<PathBuf>> {
        // SAFETY: Caller guarantees `pat` is a live non-null `FcPattern` belonging to `lib`.
        let name_cstr = unsafe { pat_get_cstr(lib, pat, FC_FAMILY, 0) }?;
        let fam_idx = self.lookup_family_idx(&name_cstr.to_string_lossy())?;
        let all = Self::unique_paths(&self.families[fam_idx]);
        let paths = prioritize_family_paths(&all, matched_path, MAX_CHAR_FALLBACK_FILES);
        (!paths.is_empty()).then_some(paths)
    }
}
