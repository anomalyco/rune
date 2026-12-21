//! Core flat-frame precompiled native Metal pipelines (`builtin_native*.metallib`) plus
//! lazy registration for offscreen layer-effects, backdrop-blur, and mipmap pipelines
//! (`effects_native*.metallib` via [`register_effects_metallib`]) and companion crates
//! (`rune-fx`, `rune-light`, `rune-media`), so first use skips naga and Metal's front end
//! (MSL to AIR) while binaries that never construct optional subsystems dead-strip their
//! `.metallib` bitcode completely under Thin LTO.
//!
//! On macOS, `builtin_native.metallib` excludes `uber (classic)` and `uber (windfoil)` because
//! `rune-render` already loads `uber_native.metallib` and `uber_windfoil_native.metallib`
//! separately. On iOS and the iOS simulator (which ship no separate uber metallib),
//! `builtin_native_ios*.metallib` keeps the uber pipelines alongside the core shaders.
//!
//! A pipeline's key hashes everything that decides the MSL naga writes for it: the WGSL (each
//! `\r\n` read as `\n`, so a CRLF checkout of the built-in sources finds them too), the
//! stage and entry point, override constants, runtime checks, whether it draws points, and the
//! slots its pipeline layout hands out. A key in a table names a function in its library,
//! so a precompiled function always binds the slots the runtime path would have given it. Any
//! other pipeline, an app's shader or a changed one, compiles at runtime as before.
//!
//! `scripts/precompile-metal-shaders.sh` regenerates the core and crate-local libraries and
//! tables: it runs rune-light's `builtin_shaders` test with `RUNE_METAL_CAPTURE` set, writes each
//! pipeline's MSL 3.0 into its own namespace, partitions the captured pipelines by owning crate,
//! and compiles them for macOS, iOS and the iOS simulator. `RUNE_DISABLE_METALLIB=1` turns
//! precompiled libraries off.

use std::fmt::{self, Write};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use rune_objc::autoreleasepool;
use rune_objc::metal::MTLLibrary;
use rune_core::sync::RwLock;

use crate::BuiltinMetalFunction;
use crate::builtin_lib::{self, BuiltinLibEvent, BuiltinLibPhase};

use super::shader::{
    Compiled, EntryPointResources, Ir, Point, ResourceBinding, function, library_static, translate,
};
use super::{Obj, Shared};

include!("builtin_table.rs");

#[cfg(any(feature = "effects-shaders", test))]
#[path = "effects_table.rs"]
mod effects_table;

#[cfg(target_os = "macos")]
static LIBRARY: &[u8] = include_bytes!("../shaders/builtin_native.metallib");
#[cfg(all(target_os = "ios", not(target_abi = "sim")))]
static LIBRARY: &[u8] = include_bytes!("../shaders/builtin_native_ios.metallib");
#[cfg(all(target_os = "ios", target_abi = "sim"))]
static LIBRARY: &[u8] = include_bytes!("../shaders/builtin_native_ios_sim.metallib");
#[cfg(not(any(target_os = "macos", target_os = "ios")))]
static LIBRARY: &[u8] = &[];

#[cfg(all(target_os = "macos", any(feature = "effects-shaders", test)))]
static EFFECTS_LIBRARY: &[u8] = include_bytes!("../shaders/effects_native.metallib");
#[cfg(all(target_os = "ios", not(target_abi = "sim"), any(feature = "effects-shaders", test)))]
static EFFECTS_LIBRARY: &[u8] = include_bytes!("../shaders/effects_native_ios.metallib");
#[cfg(all(target_os = "ios", target_abi = "sim", any(feature = "effects-shaders", test)))]
static EFFECTS_LIBRARY: &[u8] = include_bytes!("../shaders/effects_native_ios_sim.metallib");
#[cfg(all(not(any(target_os = "macos", target_os = "ios")), any(feature = "effects-shaders", test)))]
static EFFECTS_LIBRARY: &[u8] = &[];

#[derive(Clone, Copy)]
struct RegisteredLibrary {
    metallib: &'static [u8],
    sources: &'static [&'static str],
    functions: &'static [BuiltinMetalFunction],
}

/// Fast-path count of registered crate-local `.metallib` archives so core-only binaries skip the
/// registry lock on every shader lookup.
static EXTRA_COUNT: AtomicUsize = AtomicUsize::new(0);
static EXTRA_LIBRARIES: RwLock<Vec<RegisteredLibrary>> = RwLock::new(Vec::new());

/// Pipelines that found no precompiled function, for the test that keeps the tables current.
static MISSES: AtomicUsize = AtomicUsize::new(0);

/// Registers a crate-local precompiled `.metallib` alongside the core library.
///
/// Idempotent: calling with the same static slices more than once is a no-op.
pub fn register_builtin_library(
    metallib: &'static [u8],
    sources: &'static [&'static str],
    functions: &'static [BuiltinMetalFunction],
) {
    if metallib.is_empty() || functions.is_empty() {
        return;
    }
    let mut libs = EXTRA_LIBRARIES.write();
    if libs.iter().any(|existing| {
        (std::ptr::eq(existing.sources, sources) || existing.sources == sources)
            && (std::ptr::eq(existing.functions, functions) || existing.functions == functions)
    }) {
        return;
    }
    libs.push(RegisteredLibrary {
        metallib,
        sources,
        functions,
    });
    EXTRA_COUNT.store(libs.len(), Ordering::Release);
}

/// Lazily registers Rune's precompiled offscreen layer-effects, backdrop-blur, and mipmap native
/// Metal library (`effects_native*.metallib`) alongside the core flat-frame library.
///
/// Kept behind a dedicated `OnceLock` so flat-frame binaries that never touch offscreen layers,
/// backdrop blur, or mipmaps never reference `effects_native*.metallib` or `effects_table` and
/// Thin LTO dead-strips both completely from `__TEXT,__const`. Idempotent; no-op when the
/// `effects-shaders` feature is disabled outside tests.
#[inline]
pub fn register_effects_metallib() {
    #[cfg(any(feature = "effects-shaders", test))]
    {
        static REGISTERED: OnceLock<()> = OnceLock::new();
        REGISTERED.get_or_init(|| {
            register_builtin_library(
                EFFECTS_LIBRARY,
                effects_table::SOURCES,
                effects_table::FUNCTIONS,
            );
        });
    }
}

/// How many pipelines compiled at runtime because the precompiled library lacked them.
#[doc(hidden)]
pub fn builtin_misses() -> usize {
    misses()
}

/// Releases the cached precompiled `builtin_native.metallib` `MTLLibrary` on `device` when it
/// belongs to Rune's native Metal backend (`Loaded -> Cold`), dropping the Metal object outside
/// the mutex inside an autoreleasepool. Returns `true` if a loaded library was released.
pub fn drop_builtin_shader_library(device: &crate::Device) -> bool {
    #[cfg(not(feature = "test-gpu-noop"))]
    {
        device.0.drop_builtin_shader_library()
    }
    #[cfg(feature = "test-gpu-noop")]
    {
        let _ = device;
        false
    }
}

fn capture_dir() -> Option<&'static std::path::Path> {
    static DIR: OnceLock<Option<std::path::PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| std::env::var_os("RUNE_METAL_CAPTURE").map(Into::into))
        .as_deref()
}

fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let off = rune_core::env::flag("RUNE_DISABLE_METALLIB");
        !LIBRARY.is_empty() && !off && capture_dir().is_none()
    })
}

fn short(hash: &rune_core::blake3::Hash) -> String {
    hash.to_hex()[..32].to_string()
}

/// Whether `source` is a built-in shader's WGSL in the core table or any registered crate-local
/// precompiled library.
pub(super) fn known(source: &rune_core::blake3::Hash) -> bool {
    if !enabled() {
        return false;
    }
    let hex = source.to_hex();
    let key = &hex[..32];
    if SOURCES.binary_search(&key).is_ok() {
        return true;
    }
    if EXTRA_COUNT.load(Ordering::Acquire) == 0 {
        return false;
    }
    let libs = EXTRA_LIBRARIES.read();
    libs.iter()
        .any(|lib| lib.sources.binary_search(&key).is_ok())
}

#[cfg(test)]
pub(super) fn source_hashes() -> &'static [&'static str] {
    SOURCES
}

#[cfg(test)]
pub(super) fn macos_source_hashes() -> &'static [&'static str] {
    MACOS_SOURCES
}

#[cfg(test)]
pub(super) fn ios_source_hashes() -> &'static [&'static str] {
    IOS_SOURCES
}

#[cfg(test)]
pub(super) fn macos_functions() -> &'static [BuiltinMetalFunction] {
    MACOS_FUNCTIONS
}

#[cfg(test)]
pub(super) fn ios_functions() -> &'static [BuiltinMetalFunction] {
    IOS_FUNCTIONS
}

#[cfg(test)]
pub(super) fn effects_source_hashes() -> &'static [&'static str] {
    effects_table::SOURCES
}

#[cfg(test)]
pub(super) fn effects_functions() -> &'static [BuiltinMetalFunction] {
    effects_table::FUNCTIONS
}

#[cfg(test)]
pub(super) fn library_bytes() -> &'static [u8] {
    LIBRARY
}

#[cfg(test)]
pub(super) fn effects_library_bytes() -> &'static [u8] {
    EFFECTS_LIBRARY
}

#[cfg(test)]
pub(super) fn core_contains_source(hash: &rune_core::blake3::Hash) -> bool {
    let hex = hash.to_hex();
    SOURCES.binary_search(&&hex[..32]).is_ok()
}

#[cfg(test)]
pub(super) fn core_lookup_key(key: &str) -> Option<(usize, &'static [u8], BuiltinMetalFunction)> {
    FUNCTIONS
        .binary_search_by(|f| f.0.cmp(key))
        .ok()
        .map(|at| (0, LIBRARY, FUNCTIONS[at]))
}

#[cfg(test)]
pub(super) fn registered_occurrences(
    metallib: &'static [u8],
    sources: &'static [&'static str],
    functions: &'static [BuiltinMetalFunction],
) -> usize {
    EXTRA_LIBRARIES
        .read()
        .iter()
        .filter(|existing| {
            std::ptr::eq(existing.metallib, metallib)
                && std::ptr::eq(existing.sources, sources)
                && std::ptr::eq(existing.functions, functions)
        })
        .count()
}

#[cfg(test)]
pub(super) fn registered_occurrences_for_sources(sources: &'static [&'static str]) -> usize {
    EXTRA_LIBRARIES
        .read()
        .iter()
        .filter(|existing| std::ptr::eq(existing.sources, sources) || existing.sources == sources)
        .count()
}

#[cfg(test)]
pub(super) fn lookup_key(key: &str) -> Option<(usize, &'static [u8], BuiltinMetalFunction)> {
    lookup_entry(key)
}

#[cfg(test)]
pub(super) fn short_hash(hash: &rune_core::blake3::Hash) -> String {
    short(hash)
}

/// Stack-allocated 33-byte precompiled Metal function key (`"k"` plus 32 lowercase hex digits of
/// the pipeline's BLAKE3 digest).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) struct BuiltinKey([u8; 33]);

impl BuiltinKey {
    fn from_hash(hash: &rune_core::blake3::Hash) -> Self {
        let hex = hash.to_hex();
        let mut bytes = [0u8; 33];
        bytes[0] = b'k';
        bytes[1..].copy_from_slice(&hex.as_bytes()[..32]);
        Self(bytes)
    }

    /// Returns the key as a 33-byte lowercase ASCII `&str` (`"k<32 hex>"`).
    #[inline]
    pub(super) fn as_str(&self) -> &str {
        std::str::from_utf8(&self.0).expect("builtin key bytes are valid ASCII")
    }
}

impl std::ops::Deref for BuiltinKey {
    type Target = str;

    #[inline]
    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for BuiltinKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl fmt::Debug for BuiltinKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

/// Infallible `fmt::Write` adapter streaming formatted bytes straight into a BLAKE3 hasher.
struct HasherWriter<'a>(&'a mut rune_core::blake3::Hasher);

impl Write for HasherWriter<'_> {
    #[inline]
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.0.update(s.as_bytes());
        Ok(())
    }
}

pub(super) fn key(
    ir: &Ir,
    point: &Point<'_>,
    resources: &EntryPointResources,
    points: bool,
) -> BuiltinKey {
    let mut hasher = rune_core::blake3::Hasher::new();
    hasher.update(ir.hash.as_bytes());
    let Point {
        kind,
        entry,
        constants,
    } = point;
    write!(
        HasherWriter(&mut hasher),
        "{kind:?}|{entry:?}|{constants:?}|{:?}|{points}|{resources:?}",
        ir.checks
    )
    .expect("BLAKE3 fmt::Write adapter is infallible");
    BuiltinKey::from_hash(&hasher.finalize())
}

#[cfg(test)]
pub(super) fn has_function_key(key: &str) -> bool {
    lookup_entry(key).is_some()
}

fn lookup_entry(key: &str) -> Option<(usize, &'static [u8], BuiltinMetalFunction)> {
    if let Ok(at) = FUNCTIONS.binary_search_by(|f| f.0.cmp(key)) {
        return Some((0, LIBRARY, FUNCTIONS[at]));
    }
    if EXTRA_COUNT.load(Ordering::Acquire) == 0 {
        return None;
    }
    let libs = EXTRA_LIBRARIES.read();
    for (idx, lib) in libs.iter().enumerate() {
        if let Ok(at) = lib.functions.binary_search_by(|f| f.0.cmp(key)) {
            return Some((idx + 1, lib.metallib, lib.functions[at]));
        }
    }
    None
}

/// Returns the cached `MTLLibrary` for `slot`, loading `bytes` zero-copy outside the mutex on
/// `Cold` and dropping any stale or redundant handle outside the mutex inside an autoreleasepool.
///
/// Retries if a concurrent `drop_builtin_shader_library()` (`release_all`) bumped the generation
/// while this thread was loading, so lean Metal-only builds do not fall back to an absent WGSL
/// compiler on a transient rest/park race. Returns `None` immediately on permanent `Failed` or
/// `disable_all()`.
fn load_or_get(shared: &Shared, slot: usize, bytes: &'static [u8]) -> Option<Obj<MTLLibrary>> {
    const MAX_GENERATION_RETRIES: usize = 4;
    for _ in 0..MAX_GENERATION_RETRIES {
        let load_gen = {
            let state = shared.builtin.lock();
            if state.is_disabled() {
                return None;
            }
            match state.slot(slot) {
                Some(s) => match s.phase() {
                    BuiltinLibPhase::Loaded(lib) => return Some(lib.clone()),
                    BuiltinLibPhase::Failed => return None,
                    BuiltinLibPhase::Cold => s.generation(),
                },
                None => state.base_generation(),
            }
        };
        let loaded = library_static(shared, bytes).ok();
        let (outcome, retry_cold) = {
            let mut state = shared.builtin.lock();
            let outcome = builtin_lib::step(
                state.slot_mut(slot),
                BuiltinLibEvent::LoadFinished { load_gen, loaded },
            );
            let retry_cold = outcome.library.is_none()
                && !state.is_disabled()
                && matches!(
                    state.slot(slot).map(builtin_lib::BuiltinLibState::phase),
                    Some(BuiltinLibPhase::Cold)
                );
            (outcome, retry_cold)
        };
        if let Some(extra) = outcome.drop_outside_lock {
            autoreleasepool(|| drop(extra));
        }
        if outcome.library.is_some() || !retry_cold {
            return outcome.library;
        }
    }
    None
}

/// Releases all cached precompiled `MTLLibrary` handles (core + any registered crate-local
/// libraries) (`Loaded -> Cold`) and bumps the load generation so any in-flight load cannot
/// reinstall a stale library. Drops all Metal objects outside the mutex inside an autoreleasepool.
/// Returns `true` if at least one loaded library was released.
pub(super) fn drop_library(shared: &Shared) -> bool {
    let dropped = {
        let mut state = shared.builtin.lock();
        state.release_all()
    };
    let released = !dropped.is_empty();
    if released {
        autoreleasepool(|| drop(dropped));
    }
    released
}

/// Permanently latches `Failed`, invalidates in-flight loads, and drops all cached `MTLLibrary`
/// handles outside the mutex inside an autoreleasepool.
pub(super) fn disable_library(shared: &Shared) {
    let dropped = {
        let mut state = shared.builtin.lock();
        state.disable_all()
    };
    if !dropped.is_empty() {
        autoreleasepool(|| drop(dropped));
    }
}

/// The precompiled function for the pipeline `key` names, if the core or any registered
/// crate-local table has it.
pub(super) fn find(shared: &Shared, key: &str) -> Option<Compiled> {
    if !enabled() || !shared.builtin_usable() {
        return None;
    }
    let Some((slot, bytes, (_, name, sized, workgroup, workgroup_memory))) = lookup_entry(key)
    else {
        MISSES.fetch_add(1, Ordering::Relaxed);
        return None;
    };
    let library = load_or_get(shared, slot, bytes)?;
    let function = function(&library, name).ok()?;
    let sized = sized
        .iter()
        .map(|&(group, binding)| (ResourceBinding { group, binding }, 0))
        .collect();
    Some(Compiled {
        function,
        sized,
        workgroup,
        workgroup_memory: workgroup_memory.to_vec(),
        from_builtin: true,
    })
}

/// How many pipelines compiled at runtime because no precompiled table had them.
pub(crate) fn misses() -> usize {
    MISSES.load(Ordering::Relaxed)
}

/// Under `RUNE_METAL_CAPTURE`, writes the pipeline's MSL 3.0 into the directory it names, in a
/// namespace named for its hash, with its table row, source/namespace metadata, and source hash
/// marker beside it.
pub(super) fn capture(
    ir: &Ir,
    point: &Point<'_>,
    resources: &EntryPointResources,
    points: bool,
    key: &str,
) {
    let Some(dir) = capture_dir() else { return };
    let msl = translate(ir, point, resources, points, (3, 0)).unwrap_or_else(|e| panic!("{e}"));
    let split = msl
        .source
        .rfind("#include")
        .and_then(|at| msl.source[at..].find('\n').map(|n| at + n + 1))
        .unwrap_or(0);
    let (head, body) = msl.source.split_at(split);
    let sized: Vec<String> = msl
        .sized
        .iter()
        .map(|(b, _)| format!("({}, {})", b.group, b.binding))
        .collect();
    let workgroup_memory: Vec<String> =
        msl.workgroup_memory.iter().map(|n| n.to_string()).collect();
    let [x, y, z] = msl.workgroup;
    // Pipelines whose MSL is the same share one function.
    let space = format!("m{}", short(&rune_core::blake3::hash(body.as_bytes())));
    let source = short(&ir.hash);
    let write = |name: String, text: String| {
        std::fs::write(dir.join(name), text).expect("RUNE_METAL_CAPTURE: write")
    };
    write(
        format!("{space}.metal"),
        format!("{head}namespace {space} {{\n{body}\n}}\n"),
    );
    write(
        format!("{key}.row"),
        format!(
            "    (\"{key}\", \"{space}::{}\", &[{}], [{x}, {y}, {z}], &[{}]),\n",
            msl.function,
            sized.join(", "),
            workgroup_memory.join(", "),
        ),
    );
    write(format!("{key}.meta"), format!("{source} {space}\n"));
    write(format!("{source}.source"), String::new());
}
