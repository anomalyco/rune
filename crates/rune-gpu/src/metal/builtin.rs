//! Rune's, rune-fx's and rune-light's own pipelines, precompiled into `builtin_native.metallib`,
//! so their first use skips naga and Metal's front end (MSL to AIR), which is most of what a
//! pipeline costs on a cold shader cache. On iOS that includes the uber shader, which macOS
//! loads from `uber_native.metallib` instead.
//!
//! A pipeline's key hashes everything that decides the MSL naga writes for it: the WGSL (each
//! `\r\n` read as `\n`, so a CRLF checkout of the built-in sources finds them too), the
//! stage and entry point, override constants, runtime checks, whether it draws points, and the
//! slots its pipeline layout hands out. A key in the table names a function in the library,
//! so a precompiled function always binds the slots the runtime path would have given it. Any
//! other pipeline, an app's shader or a changed one, compiles at runtime as before.
//!
//! `scripts/precompile-metal-shaders.sh` regenerates the library and `builtin_table.rs`: it runs
//! rune-light's `builtin_shaders` test, which builds every built-in pipeline with
//! `RUNE_METAL_CAPTURE` set, so this module writes each one's MSL, in MSL 3.0, into its own
//! namespace, and compiles it for macOS, iOS and the iOS simulator. `RUNE_DISABLE_METALLIB=1`
//! turns the library off.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use objc2::rc::autoreleasepool;
use objc2_metal::MTLLibrary;

use crate::builtin_lib::{self, BuiltinLibEvent, BuiltinLibPhase};

use super::{Obj, Shared};
use super::shader::{
    Compiled, EntryPointResources, Ir, Point, ResourceBinding, function, library_static, translate,
};

include!("builtin_table.rs");

#[cfg(target_os = "macos")]
const LIBRARY: &[u8] = include_bytes!("../shaders/builtin_native.metallib");
#[cfg(all(target_os = "ios", not(target_abi = "sim")))]
const LIBRARY: &[u8] = include_bytes!("../shaders/builtin_native_ios.metallib");
#[cfg(all(target_os = "ios", target_abi = "sim"))]
const LIBRARY: &[u8] = include_bytes!("../shaders/builtin_native_ios_sim.metallib");
#[cfg(not(any(target_os = "macos", target_os = "ios")))]
const LIBRARY: &[u8] = &[];

/// Pipelines that found no precompiled function, for the test that keeps the table current.
static MISSES: AtomicUsize = AtomicUsize::new(0);

fn capture_dir() -> Option<&'static std::path::Path> {
    static DIR: OnceLock<Option<std::path::PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| std::env::var_os("RUNE_METAL_CAPTURE").map(Into::into)).as_deref()
}

fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let off = rune_core::env::flag("RUNE_DISABLE_METALLIB");
        !LIBRARY.is_empty() && !off && capture_dir().is_none()
    })
}

fn short(hash: &blake3::Hash) -> String {
    hash.to_hex()[..32].to_string()
}

/// Whether `source` is a built-in shader's WGSL.
pub(super) fn known(source: &blake3::Hash) -> bool {
    enabled() && SOURCES.binary_search(&short(source).as_str()).is_ok()
}

#[cfg(test)]
pub(super) fn source_hashes() -> &'static [&'static str] {
    SOURCES
}

#[cfg(test)]
pub(super) fn short_hash(hash: &blake3::Hash) -> String {
    short(hash)
}

pub(super) fn key(ir: &Ir, point: &Point<'_>, resources: &EntryPointResources, points: bool) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(ir.hash.as_bytes());
    let Point { kind, entry, constants } = point;
    hasher.update(format!("{kind:?}|{entry:?}|{constants:?}|{:?}|{points}|{resources:?}", ir.checks).as_bytes());
    format!("k{}", short(&hasher.finalize()))
}

/// Returns the cached builtin `MTLLibrary`, loading `LIBRARY` zero-copy outside the mutex on
/// `Cold` and dropping any stale or redundant handle outside the mutex inside an autoreleasepool.
fn load_or_get(shared: &Shared) -> Option<Obj<dyn MTLLibrary>> {
    let load_gen = {
        let state = shared.builtin.lock();
        match state.phase() {
            BuiltinLibPhase::Loaded(lib) => return Some(lib.clone()),
            BuiltinLibPhase::Failed => return None,
            BuiltinLibPhase::Cold => state.generation(),
        }
    };
    let loaded = library_static(shared, LIBRARY).ok();
    let outcome = {
        let mut state = shared.builtin.lock();
        builtin_lib::step(&mut state, BuiltinLibEvent::LoadFinished { load_gen, loaded })
    };
    if let Some(extra) = outcome.drop_outside_lock {
        autoreleasepool(|_| drop(extra));
    }
    outcome.library
}

/// Releases the cached precompiled `MTLLibrary` (`Loaded -> Cold`) and bumps the load generation
/// so any in-flight load cannot reinstall a stale library. Drops the Metal object outside the
/// mutex inside an autoreleasepool. Returns `true` if a loaded library was released.
pub(super) fn drop_library(shared: &Shared) -> bool {
    let outcome = {
        let mut state = shared.builtin.lock();
        builtin_lib::step(&mut state, BuiltinLibEvent::Release)
    };
    if let Some(old) = outcome.drop_outside_lock {
        autoreleasepool(|_| drop(old));
        true
    } else {
        false
    }
}

/// Permanently latches `Failed`, invalidates in-flight loads, and drops any cached `MTLLibrary`
/// outside the mutex inside an autoreleasepool.
pub(super) fn disable_library(shared: &Shared) {
    let outcome = {
        let mut state = shared.builtin.lock();
        builtin_lib::step(&mut state, BuiltinLibEvent::Disable)
    };
    if let Some(old) = outcome.drop_outside_lock {
        autoreleasepool(|_| drop(old));
    }
}

/// The precompiled function for the pipeline `key` names, if the table has it.
pub(super) fn find(shared: &Shared, key: &str) -> Option<Compiled> {
    if !enabled() || !shared.builtin_usable() { return None }
    let Ok(at) = FUNCTIONS.binary_search_by(|f| f.0.cmp(key)) else {
        MISSES.fetch_add(1, Ordering::Relaxed);
        return None;
    };
    let (_, name, sized, workgroup, workgroup_memory) = FUNCTIONS[at];
    let library = load_or_get(shared)?;
    let function = function(&library, name).ok()?;
    let sized = sized.iter().map(|&(group, binding)| (ResourceBinding { group, binding }, 0)).collect();
    Some(Compiled { function, sized, workgroup, workgroup_memory: workgroup_memory.to_vec(), from_builtin: true })
}

/// How many pipelines compiled at runtime because the table lacked them.
pub(crate) fn misses() -> usize {
    MISSES.load(Ordering::Relaxed)
}

/// Under `RUNE_METAL_CAPTURE`, writes the pipeline's MSL 3.0 into the directory it names, in a
/// namespace named for its hash, with its table row and its source's hash beside it.
pub(super) fn capture(ir: &Ir, point: &Point<'_>, resources: &EntryPointResources, points: bool, key: &str) {
    let Some(dir) = capture_dir() else { return };
    let msl = translate(ir, point, resources, points, (3, 0)).unwrap_or_else(|e| panic!("{e}"));
    let split = msl.source.rfind("#include").and_then(|at| msl.source[at..].find('\n').map(|n| at + n + 1)).unwrap_or(0);
    let (head, body) = msl.source.split_at(split);
    let sized: Vec<String> = msl.sized.iter().map(|(b, _)| format!("({}, {})", b.group, b.binding)).collect();
    let workgroup_memory: Vec<String> = msl.workgroup_memory.iter().map(|n| n.to_string()).collect();
    let [x, y, z] = msl.workgroup;
    // Pipelines whose MSL is the same share one function.
    let space = format!("m{}", short(&blake3::hash(body.as_bytes())));
    let write = |name: String, text: String| std::fs::write(dir.join(name), text).expect("RUNE_METAL_CAPTURE: write");
    write(format!("{space}.metal"), format!("{head}namespace {space} {{\n{body}\n}}\n"));
    write(
        format!("{key}.row"),
        format!(
            "    (\"{key}\", \"{space}::{}\", &[{}], [{x}, {y}, {z}], &[{}]),\n",
            msl.function,
            sized.join(", "),
            workgroup_memory.join(", "),
        ),
    );
    write(format!("{}.source", short(&ir.hash)), String::new());
}
