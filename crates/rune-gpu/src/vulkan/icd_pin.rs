//! Pins Vulkan ICD shared objects loaded by `libvulkan.so.1` on Linux so `vkDestroyInstance`
//! cannot `dlclose` and unmap driver code ahead of process-exit `atexit` and TLS destructors.
//!
//! `rune-vk-ffi` already opens `libvulkan.so.1` with `RTLD_NODELETE`, and `with_direct_drivers`
//! does the same for directly loaded ICDs. On the default loader path, however, `libvulkan.so.1`
//! opens ICDs (such as Mesa Lavapipe's `libvulkan_lvp.so` and its `libLLVM` dependency) without
//! `RTLD_NODELETE` and calls `dlclose` inside `vkDestroyInstance`, which can race with driver
//! worker threads or C++ `__cxa_atexit` / TLS teardown during `exit()`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem;
use std::ffi::CString;
use std::sync::{Mutex, PoisonError};

use super::vk_ffi as vk;

/// Upper bound on distinct pinned ICD paths tracked for deduplication in one process.
pub(crate) const MAX_TRACKED_ICDS: usize = 64;

/// Flags used to probe an already-loaded candidate without loading it or running constructors.
pub(crate) const PROBE_FLAGS: c_int = libc::RTLD_LAZY | libc::RTLD_LOCAL | libc::RTLD_NOLOAD;

/// Flags used to promote an already-loaded Vulkan ICD to remain mapped until process exit.
pub(crate) const PIN_FLAGS: c_int = PROBE_FLAGS | libc::RTLD_NODELETE;

/// ICD paths already pinned in this process so repeated `VulkanInstance::new` calls do not
/// repeatedly increment dynamic-linker reference counts.
static PINNED_ICDS: Mutex<Vec<CString>> = Mutex::new(Vec::new());

fn is_so_ext(suffix: &[u8]) -> bool {
    let Some(rest) = suffix.strip_prefix(b".so") else {
        return false;
    };
    if rest.is_empty() {
        return true;
    }
    let Some(ver) = rest.strip_prefix(b".") else {
        return false;
    };
    ver.split(|&b| b == b'.')
        .all(|part| !part.is_empty() && part.iter().all(u8::is_ascii_digit))
}

fn is_named_so(base: &[u8], stem: &[u8]) -> bool {
    base.strip_prefix(stem).is_some_and(is_so_ext)
}

/// Returns `true` when `path`'s final path component matches a known Vulkan ICD shared-object
/// naming pattern (excluding the `libvulkan.so*` loader itself, which `Entry::load` already opens
/// with `RTLD_NODELETE`).
///
/// This is only a cheap pre-filter before verifying the `vk_icdGetInstanceProcAddr` export with
/// `RTLD_NOLOAD`, so unrelated loaded libraries are never passed to `dlopen`.
#[must_use]
pub(crate) fn is_vulkan_icd_candidate(path: &[u8]) -> bool {
    let base = match path.iter().rposition(|&b| b == b'/') {
        Some(idx) => &path[idx + 1..],
        None => path,
    };
    if let Some(rest) = base.strip_prefix(b"libvulkan_") {
        return rest
            .windows(3)
            .enumerate()
            .any(|(i, w)| i > 0 && w == b".so" && is_so_ext(&rest[i..]));
    }
    is_named_so(base, b"libvk_swiftshader")
        || is_named_so(base, b"amdvlk64")
        || is_named_so(base, b"amdvlk32")
        || is_named_so(base, b"libGLX_nvidia")
}

/// Collects `dlpi_name` paths of currently loaded shared objects matching
/// [`is_vulkan_icd_candidate`].
///
/// Paths are copied out of the `dl_iterate_phdr` callback so callers never invoke `dlopen`,
/// `dlsym`, or `dlclose` while the dynamic linker holds its iteration lock.
#[must_use]
pub(crate) fn collect_loaded_icd_candidates() -> Vec<CString> {
    unsafe extern "C" fn visit(
        info: *mut libc::dl_phdr_info,
        size: libc::size_t,
        data: *mut c_void,
    ) -> c_int {
        let min_size =
            mem::offset_of!(libc::dl_phdr_info, dlpi_name) + mem::size_of::<*const c_char>();
        if info.is_null() || data.is_null() || size < min_size {
            return 0;
        }
        // SAFETY: `dl_iterate_phdr` provides a valid, aligned `dl_phdr_info` of at least `size`
        // bytes covering `dlpi_name`; reading through a raw field pointer avoids asserting
        // validity of trailing fields beyond `size`.
        let name_ptr = unsafe { (&raw const (*info).dlpi_name).read() };
        if name_ptr.is_null() {
            return 0;
        }
        // SAFETY: `dlpi_name` is a NUL-terminated string owned by the dynamic linker and valid
        // for the duration of this callback.
        let name = unsafe { CStr::from_ptr(name_ptr) };
        if is_vulkan_icd_candidate(name.to_bytes()) {
            // SAFETY: `data` is the exclusive `&raw mut out` passed to `dl_iterate_phdr` on this
            // thread and is never aliased while `visit` executes.
            let out = unsafe { &mut *data.cast::<Vec<CString>>() };
            out.push(name.to_owned());
        }
        0
    }

    let mut out: Vec<CString> = Vec::new();
    // SAFETY: `visit` only reads `dlpi_name` and appends to `out`, which outlives the call and is
    // not accessed concurrently; `visit` never calls `dlopen`, `dlsym`, or `dlclose`.
    unsafe {
        libc::dl_iterate_phdr(Some(visit), (&raw mut out).cast::<c_void>());
    }
    out
}

/// Pins a single already-loaded Vulkan ICD at `path` if it exports `vk_icdGetInstanceProcAddr`.
///
/// Returns `true` when `path` was confirmed to be a loaded Vulkan ICD and pinned.
pub(crate) fn pin_loaded_icd(path: &CStr) -> bool {
    // SAFETY: `RTLD_NOLOAD` never loads a new shared object or executes `.init_array`; it only
    // returns a handle to an already-loaded object matching `path` (or `None` if not loaded).
    let Some(probe) = (unsafe { vk::DynLib::open(path, PROBE_FLAGS) }) else {
        return false;
    };
    // SAFETY: `probe` is a live `dlopen` handle and the symbol name is NUL-terminated; we only
    // check whether the mandatory Vulkan ICD bootstrap export exists and never call it.
    let is_icd = unsafe { probe.sym(c"vk_icdGetInstanceProcAddr") }.is_some();
    if !is_icd {
        return false;
    }
    // SAFETY: `path` is already loaded and verified to be a Vulkan ICD; `RTLD_NOLOAD |
    // RTLD_NODELETE` promotes the existing link map to non-deletable without loading new code.
    if let Some(pinned) = unsafe { vk::DynLib::open(path, PIN_FLAGS) } {
        // Intentionally retain one handle (plus `RTLD_NODELETE`) for the process lifetime so
        // `vkDestroyInstance`'s `dlclose` cannot unmap the ICD or its `DT_NEEDED` dependencies
        // (such as `libLLVM`) before `exit()`. `probe` drops and releases its own extra reference.
        mem::forget(pinned);
    } else {
        // Fallback if a libc rejects `RTLD_NODELETE` promotion alongside `RTLD_NOLOAD`: keeping
        // `probe` open still holds the ICD's dynamic-linker reference count at >= 1 until exit.
        mem::forget(probe);
    }
    true
}

/// Filters `candidates` to unique paths absent from `already_pinned`, invoking `pin` once per
/// unseen candidate and returning the paths for which `pin` returned `true`.
#[must_use]
pub(crate) fn pin_unseen_candidates(
    candidates: Vec<CString>,
    already_pinned: &[CString],
    mut pin: impl FnMut(&CStr) -> bool,
) -> Vec<CString> {
    let mut newly_pinned = Vec::new();
    let mut seen = Vec::new();
    for path in candidates {
        if already_pinned.contains(&path) || seen.contains(&path) {
            continue;
        }
        if pin(&path) {
            newly_pinned.push(path.clone());
        }
        seen.push(path);
    }
    newly_pinned
}

/// Appends unique entries from `newly_pinned` into `tracked`, capped at [`MAX_TRACKED_ICDS`].
pub(crate) fn record_pinned_paths(tracked: &mut Vec<CString>, newly_pinned: Vec<CString>) {
    for path in newly_pinned {
        if tracked.len() >= MAX_TRACKED_ICDS {
            break;
        }
        if !tracked.contains(&path) {
            tracked.push(path);
        }
    }
}

/// Pins every currently loaded Vulkan ICD in this process with `RTLD_NOLOAD | RTLD_NODELETE`
/// (and retains one `dlopen` handle per unique ICD path) so a subsequent `vkDestroyInstance`
/// cannot unmap the driver before process exit.
///
/// Never loads new shared objects, never runs `.init_array` constructors, never holds a mutex
/// across `dlopen`, and never calls `dlopen` inside `dl_iterate_phdr`.
pub(crate) fn pin_loaded_icds() {
    let candidates = collect_loaded_icd_candidates();
    if candidates.is_empty() {
        return;
    }
    let already_pinned = {
        let guard = PINNED_ICDS.lock().unwrap_or_else(PoisonError::into_inner);
        guard.clone()
    };
    let newly_pinned = pin_unseen_candidates(candidates, &already_pinned, pin_loaded_icd);
    if newly_pinned.is_empty() {
        return;
    }
    let mut guard = PINNED_ICDS.lock().unwrap_or_else(PoisonError::into_inner);
    record_pinned_paths(&mut guard, newly_pinned);
}

#[cfg(test)]
#[must_use]
pub(crate) fn pinned_icds_snapshot() -> Vec<CString> {
    let guard = PINNED_ICDS.lock().unwrap_or_else(PoisonError::into_inner);
    guard.clone()
}
