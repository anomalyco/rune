//! Live-reload support: on desktop, `rune dev` / `scripts/rune-dev` drives `subsecond` (`dx`) and
//! native `cdylib` patching (validating edits before `dx` sees them). On `wasm32`, `hot` compiles
//! without `subsecond` patching; use `scripts/web-build.sh --dev --watch` (with optional `--split`)
//! for in-page module swaps and cold-chunk hot-swapping.
//! Long-lived state belongs to Runtime, never to tip-crate statics or cached view trait objects.

use std::any::Any;
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvError, RecvTimeoutError};
#[cfg(any(test, feature = "test-hooks"))]
#[allow(unused_imports)] use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use crate::time::UNIX_EPOCH;

use rune_json::{Value, json};

use crate::render::{Gpu, OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR, Offscreen, Renderer};
#[cfg(any(test, feature = "test-hooks"))]
#[allow(unused_imports)] use crate::runtime::Waker;
#[cfg(any(test, feature = "test-hooks"))]
#[allow(unused_imports)] use crate::runtime::hot::ENABLED;
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use crate::runtime::hot::Hub;
use crate::runtime::hot::atomic_write;
#[cfg(not(target_arch = "wasm32"))]
pub use crate::runtime::hot::{
    CDYLIB_CONTROL_ENV, CDYLIB_DIR_ENV, HOT_ABI_VERSION, HOT_DESCRIPTOR_SYMBOL, HOT_VIEW_SYMBOL,
    HotAbiDescriptor, HotAbiMismatch, HotLibrary, HotLibraryError, HotViewSlot, HotViewTable,
    KEEP_GENERATIONS, RUNE_DYLIB_ABI_FINGERPRINT, RUNE_DYLIB_ABI_HASH, ReloadOutcome, StagedCdylib,
    cdylib_extension, cleanup_stale_generations, dylib_abi_hash, latest_staged_cdylib,
    parse_shadow_generation, send_restart_required, shadow_filename, shadow_filename_for,
    take_staged_cdylib,
};
#[cfg(not(target_arch = "wasm32"))]
#[allow(unused_imports)]
#[doc(hidden)] pub use crate::runtime::hot::{
    HotArg, HotCloneArg, patched_or_original, wrap_args_1, wrap_args_2, wrap_args_3,
};
#[doc(hidden)] pub use crate::runtime::hot::{Session, original_only, originals_only};
use crate::runtime::{AppDriver, Env, RuntimeCore};
use crate::tooling::{AppSpec, Args, path_error, runtime_for_configured, tree_json_core};

#[cfg(all(
    unix,
    not(target_os = "macos"),
    not(target_os = "ios"),
    not(target_os = "android")
))]
#[allow(unsafe_code)]
#[doc(hidden)] pub mod raw {
    use std::ffi::CString;
    use std::path::Path;

    use super::HotLibraryError;

    /// Opens `path` via `rune_unix::Library` and intentionally leaks the boxed handle so loaded
    /// hot-reload `cdylib` generations stay mapped for the process lifetime and are never
    /// `dlclose`d while closures, vtables, or `&'static str`s from previous generations may remain
    /// live.
    #[doc(hidden)] pub unsafe fn open(path: &Path) -> Result<*mut (), HotLibraryError> {
        // SAFETY: caller upholds `HotLibrary::load_*` safety contract for `path`; the boxed
        // `rune_unix::Library` is leaked via `Box::into_raw` and never dropped or `dlclose`d.
        let lib = unsafe { rune_unix::Library::open(path) }.map_err(|err| {
            HotLibraryError::LoadFailed {
                path: path.to_path_buf(),
                detail: err.to_string(),
            }
        })?;
        Ok(Box::into_raw(Box::new(lib)).cast::<()>())
    }

    #[doc(hidden)] pub unsafe fn symbol(handle: *mut (), name: &str) -> Result<*const (), HotLibraryError> {
        let c_name = CString::new(name).map_err(|_| HotLibraryError::InvalidSymbol {
            symbol: name.to_owned(),
        })?;
        // SAFETY: `handle` was returned by `open` via `Box::into_raw(Box::new(lib))`, is never
        // freed or mutated for the process lifetime, and `rune_unix::Library` is `Sync`.
        let lib = unsafe { &*handle.cast::<rune_unix::Library>() };
        let ptr = lib
            .get_raw(&c_name)
            .map_err(|err| HotLibraryError::SymbolNotFound {
                symbol: name.to_owned(),
                detail: err.to_string(),
            })?;
        Ok(ptr.as_ptr().cast_const().cast::<()>())
    }
}

#[cfg(any(target_os = "macos", target_os = "ios", target_os = "android"))]
#[allow(unsafe_code)]
#[doc(hidden)] pub mod raw {
    use std::ffi::{CStr, CString};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    use super::HotLibraryError;

    /// Opens `path` via `libc::dlopen` without ever calling `dlclose`, so hot-reloaded `cdylib`
    /// code, vtables, and `&'static` data stay valid for the process lifetime.
    #[doc(hidden)] pub unsafe fn open(path: &Path) -> Result<*mut (), HotLibraryError> {
        let c_path =
            CString::new(path.as_os_str().as_bytes()).map_err(|_| HotLibraryError::LoadFailed {
                path: path.to_path_buf(),
                detail: "library path contains interior NUL byte".to_owned(),
            })?;
        // SAFETY: caller upholds `HotLibrary::load_*` safety contract for `path`; `c_path` is a
        // valid NUL-terminated path and `RTLD_NOW | RTLD_LOCAL` avoids global namespace
        // collisions. The returned handle is pinned for the process lifetime.
        let handle = unsafe { libc::dlopen(c_path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if handle.is_null() {
            return Err(HotLibraryError::LoadFailed {
                path: path.to_path_buf(),
                detail: last_dlerror(),
            });
        }
        Ok(handle.cast::<()>())
    }

    #[doc(hidden)] pub unsafe fn symbol(handle: *mut (), name: &str) -> Result<*const (), HotLibraryError> {
        let c_name = CString::new(name).map_err(|_| HotLibraryError::InvalidSymbol {
            symbol: name.to_owned(),
        })?;
        // SAFETY: `handle` is a non-null `dlopen` handle returned by `open`, pinned for the
        // process lifetime, and `c_name` is NUL-terminated.
        let ptr = unsafe { libc::dlsym(handle.cast::<libc::c_void>(), c_name.as_ptr()) };
        if ptr.is_null() {
            return Err(HotLibraryError::SymbolNotFound {
                symbol: name.to_owned(),
                detail: last_dlerror(),
            });
        }
        Ok(ptr.cast_const().cast::<()>())
    }

    #[doc(hidden)] pub fn last_dlerror() -> String {
        // SAFETY: `dlerror` returns NULL or a NUL-terminated error message string.
        let ptr = unsafe { libc::dlerror() };
        if ptr.is_null() {
            "dynamic loader error".to_owned()
        } else {
            // SAFETY: `ptr` is non-null and NUL-terminated per POSIX `dlerror`.
            unsafe { CStr::from_ptr(ptr) }
                .to_string_lossy()
                .into_owned()
        }
    }
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
#[doc(hidden)] pub mod raw {
    use std::ffi::CString;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    use rune_win32::Win32::Foundation::{GetLastError, HMODULE};
    use rune_win32::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

    use super::HotLibraryError;

    /// Opens `path` via `LoadLibraryW` without ever calling `FreeLibrary`, so hot-reloaded DLL
    /// code, vtables, and `&'static` data stay valid for the process lifetime.
    #[doc(hidden)] pub unsafe fn open(path: &Path) -> Result<*mut (), HotLibraryError> {
        let wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: caller upholds `HotLibrary::load_*` safety contract for `path`; `wide` is a
        // valid NUL-terminated UTF-16 path and the loaded module stays pinned for the process
        // lifetime.
        let module: HMODULE = unsafe { LoadLibraryW(wide.as_ptr()) };
        if module.is_null() {
            // SAFETY: reads this thread's last Win32 error immediately after failure.
            let code = unsafe { GetLastError() };
            return Err(HotLibraryError::LoadFailed {
                path: path.to_path_buf(),
                detail: format!("LoadLibraryW failed (Win32 error {code})"),
            });
        }
        Ok(module.cast::<()>())
    }

    #[doc(hidden)] pub unsafe fn symbol(handle: *mut (), name: &str) -> Result<*const (), HotLibraryError> {
        let c_name = CString::new(name).map_err(|_| HotLibraryError::InvalidSymbol {
            symbol: name.to_owned(),
        })?;
        // SAFETY: `handle` is a non-null `HMODULE` returned by `open`, pinned for the process
        // lifetime, and `c_name` is NUL-terminated.
        let proc = unsafe { GetProcAddress(handle.cast(), c_name.as_ptr().cast::<u8>()) };
        match proc {
            Some(func) => Ok(func as *const ()),
            None => {
                // SAFETY: reads this thread's last Win32 error immediately after failure.
                let code = unsafe { GetLastError() };
                Err(HotLibraryError::SymbolNotFound {
                    symbol: name.to_owned(),
                    detail: format!("GetProcAddress failed (Win32 error {code})"),
                })
            }
        }
    }
}

/// Registers the host OS dynamic-library loader hooks with `crate::runtime::hot`.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn ensure_dlopen_hooks() {
    crate::runtime::hot::register_dlopen_hooks(crate::runtime::hot::HotDlopenHooks {
        open: raw::open,
        symbol: raw::symbol,
    });
}

#[cfg(target_arch = "wasm32")]
#[doc(hidden)] pub fn ensure_dlopen_hooks() {}

#[doc(hidden)] pub fn enable() {
    ensure_dlopen_hooks();
    crate::runtime::hot::enable();
}

/// `RUNE_HOT=1` enables live editing like `--hot`, for apps that keep their argv from Rune.
#[doc(hidden)] pub fn enable_from_env() {
    ensure_dlopen_hooks();
    crate::runtime::hot::enable_from_env();
}

pub fn enabled() -> bool {
    ensure_dlopen_hooks();
    crate::runtime::hot::enabled()
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn enable_for_tests() {
    ensure_dlopen_hooks();
    crate::runtime::hot::enable_for_tests();
}

/// `--snap-on-patch` for a window from `rune::run`, `App::run`, `run_windows*`,
/// `WindowSpec::from_app` or `App::window`: the same typed `Runtime<S>` a native window
/// builds, so its view and callbacks patch the way they do on screen.
#[doc(hidden)] pub fn snap_window<S: 'static>(app: crate::App<S>, args: Args) -> Result<(), String> {
    rune_host::app::headless_run::note_headless_runtime();
    let (spec, state, _, runtime) = app.try_into_parts(args.scene.as_deref())?;
    headless(&spec, state, args, runtime);
    Ok(())
}

/// Publishes one snapshot's PNG and the JSON tree beside it, through a temporary PNG so a
/// reader never sees half a frame. A dev tool's write failing (a disk filling, a folder
/// removed) is reported, not a panic: the app keeps running and the next request retries.
#[doc(hidden)] pub fn publish_snapshot(png: &Path, pixels: &[u8], tree: &Value, (w, h): (u32, u32)) -> Result<(), String> {
    let temp = png.with_extension("tmp.png");
    if let Some(parent) = temp.parent().filter(|p| !p.as_os_str().is_empty()) { std::fs::create_dir_all(parent).map_err(|e| path_error(parent, &e))?; }
    #[cfg(feature = "png")]
    {
        let opts = rune_codecs::png::EncodeOptions {
            compression: 1,
            ..rune_codecs::png::EncodeOptions::default()
        };
        let bytes = rune_codecs::png::encode_rgba8_with_options(w, h, pixels, &opts)
            .map_err(|e| path_error(&temp, &e))?;
        std::fs::write(&temp, bytes).map_err(|e| path_error(&temp, &e))?;
    }
    #[cfg(not(feature = "png"))]
    {
        let bytes = rune_transfer::drag_out::encode_png_stored(w, h, pixels)
            .ok_or_else(|| path_error(&temp, &"invalid PNG dimensions or RGBA buffer"))?;
        std::fs::write(&temp, bytes).map_err(|e| path_error(&temp, &e))?;
    }
    std::fs::rename(&temp, png).map_err(|e| path_error(png, &e))?;
    let json = rune_json::to_vec_pretty(tree).map_err(|e| path_error(png, &e))?;
    let json_path = png.with_extension("json");
    atomic_write(&json_path, &json).map_err(|e| path_error(&json_path, &e))
}

#[cfg(any(test, feature = "test-hooks"))]
#[inline]
#[doc(hidden)] pub fn control_input<S: 'static>(rt: &mut crate::Runtime<S>, command: &Value) {
    let (core, mut app) = rt.split_mut();
    control_input_core(core, &mut app, command);
}

#[doc(hidden)] pub fn control_input_core(core: &mut RuntimeCore, app: &mut dyn AppDriver, command: &Value) {
    if let Some(tap) = command.get("tap") {
        if let Some((x, y)) = tap.as_str().and_then(|key| core.find(key)) {
            core.pointer_move(app, x, y);
            core.pointer_down(app, x, y);
            core.pointer_up(app, x, y);
        } else {
            eprintln!("rune-hot: skipping tap: expected an existing element key");
        }
    }
    if let Some(scroll) = command.get("scroll") {
        let as_f32 = |v: &Value| match v {
            Value::Int(i) => Some(*i as f32),
            Value::Uint(u) => Some(*u as f32),
            Value::Float(f) if f.is_finite() => Some(*f as f32),
            _ => None,
        };
        let parsed = scroll.as_array().and_then(|arr| match arr {
            [x, y, dy] => Some([as_f32(x)?, as_f32(y)?, as_f32(dy)?]),
            _ => None,
        });
        match parsed {
            Some([x, y, dy]) if [x, y, dy].iter().all(|v| v.is_finite()) => core.wheel(x, y, dy),
            _ => eprintln!("rune-hot: skipping scroll: expected three finite numbers [x,y,dy]"),
        }
    }
}

/// Persistent offscreen GPU session. A control file is an atomically replaced JSON request:
/// `{"id":1,"tap":"login"}`, `{"id":2,"scroll":[800,400,100]}`,
/// `{"id":3,"pause":true}`, `{"id":4,"step":0.05}`, or `{"id":5,"quit":true}`.
/// Every request and patch publishes a PNG + JSON tree, then a flushed completion marker.
#[inline]
#[doc(hidden)] pub fn headless<S: 'static>(spec: &AppSpec<S>, state: Box<S>, args: Args, mut runtime: crate::app::RuntimeConfig<S>) {
    assert!(enabled(), "--snap-on-patch requires --hot or RUNE_HOT=1 (use scripts/rune-dev)");
    runtime.respect_user_font_smoothing = false;
    if let Some(mode) = args.font_smoothing { runtime.font_smoothing = mode; }
    let size = args.size.unwrap_or(spec.size);
    let scale = args.scale.unwrap_or(2.0);
    let (wake, sleep) = std::sync::mpsc::sync_channel(1);
    let mut rt = runtime_for_configured(spec, state, size, Env { system_dark: args.theme.as_deref() != Some("light"), scale }, Arc::new(move || { wake.try_send(()).ok(); }), Some(runtime));
    let state_addr = format!("{:p}", crate::runtime::handler_state_ref(&rt.state) as *const dyn Any as *const ());
    let (core, mut app) = rt.split_mut();
    headless_core(core, &mut app, state_addr, size, scale, args, sleep);
}

/// Active animation cadence (~62.5 Hz) while `--snap-on-patch` is animating.
const HOT_FRAME_INTERVAL: Duration = Duration::from_millis(16);
/// Bounded poll cadence for `--hot-control` (no safe filesystem watcher dependency in
/// `rune-devtools`).
const HOT_CONTROL_POLL_INTERVAL: Duration = Duration::from_millis(16);

enum HotWake {
    Woken,
    TimedOut,
    Disconnected,
}

/// Bound on queued wake tokens drained per iteration so a sustained producer cannot starve the
/// hot-reload loop (including when a caller passes an unbounded `Receiver<()>` to `headless_core`).
const MAX_DRAIN_WAKES: usize = 64;

fn drain_wakes(sleep: &Receiver<()>) -> bool {
    let mut woken = false;
    for _ in 0..MAX_DRAIN_WAKES {
        if sleep.try_recv().is_err() {
            break;
        }
        woken = true;
    }
    woken
}

fn next_timer_wait(core: &RuntimeCore, elapsed_s: f64) -> Option<Duration> {
    let rem = core.wake_deadline()? - (core.clock + elapsed_s);
    if rem.is_nan() {
        return None;
    }
    if rem <= 0.0 {
        return Some(Duration::ZERO);
    }
    Duration::try_from_secs_f64(rem).ok()
}

fn hot_wait_timeout(
    core: &RuntimeCore,
    paused: bool,
    has_control: bool,
    elapsed_s: f64,
    floor: Duration,
) -> Option<Duration> {
    let wait = if paused {
        None
    } else if core.animating {
        Some(HOT_FRAME_INTERVAL)
    } else {
        next_timer_wait(core, elapsed_s).map(|d| d.max(floor))
    };
    if has_control {
        Some(wait.map_or(HOT_CONTROL_POLL_INTERVAL, |d| d.min(HOT_CONTROL_POLL_INTERVAL)))
    } else {
        wait
    }
}

fn wait_for_hot_wake(sleep: &Receiver<()>, timeout: Option<Duration>) -> HotWake {
    if drain_wakes(sleep) {
        return HotWake::Woken;
    }
    match timeout {
        Some(dur) => match sleep.recv_timeout(dur) {
            Ok(()) => {
                drain_wakes(sleep);
                HotWake::Woken
            }
            Err(RecvTimeoutError::Timeout) => HotWake::TimedOut,
            Err(RecvTimeoutError::Disconnected) => {
                if !dur.is_zero() {
                    std::thread::sleep(dur);
                }
                HotWake::TimedOut
            }
        },
        None => match sleep.recv() {
            Ok(()) => {
                drain_wakes(sleep);
                HotWake::Woken
            }
            Err(RecvError) => HotWake::Disconnected,
        },
    }
}

#[doc(hidden)] pub fn headless_core(
    core: &mut RuntimeCore,
    app: &mut dyn AppDriver,
    state_addr: String,
    size: (f32, f32),
    scale: f32,
    args: Args,
    sleep: Receiver<()>,
) {
    headless_core_ref(core, app, &state_addr, size, scale, &args, &sleep);
}

#[inline(never)]
pub(crate) fn headless_core_ref(
    core: &mut RuntimeCore,
    app: &mut dyn AppDriver,
    state_addr: &str,
    size: (f32, f32),
    scale: f32,
    args: &Args,
    sleep: &Receiver<()>,
) {
    if let Some(bars) = args.scroll_bars { core.set_system_scroll_bars(bars); }
    args.apply_accessibility_preferences(core);
    let srgb_blend = core.srgb_blend();
    let target_format = if srgb_blend { OFFSCREEN_FORMAT } else { OFFSCREEN_FORMAT_LINEAR };
    let (gpu, mut renderer) = Gpu::for_headless_setup(rune_gpu::Features::empty(), |gpu| {
        Renderer::try_new_classified(&gpu.device, target_format)
            .map_err(crate::render::SurfaceSetupError::from_shader)
    })
    .unwrap_or_else(|e| panic!("{}", e.message));
    renderer.set_srgb_blend(srgb_blend);
    let (w, h) = ((size.0 * scale).round() as u32, (size.1 * scale).round() as u32);
    let mut target = Offscreen::with_format(&gpu.device, w, h, target_format);
    let png = args.snap_on_patch.as_ref().unwrap();
    let mut first = true;
    let mut paused = false;
    let mut command = Value::Null;
    let mut previous = crate::time::now();
    let has_control = args.hot_control.is_some();
    let mut woken = true;
    loop {
        let now = crate::time::now();
        let elapsed = (now - previous).as_secs_f64();
        // `None`: a frame `elapsed` after the last, under the shared frame rule.
        let mut fixed = (first || paused).then_some(0.0);
        previous = now;
        let mut requested = false;
        if !first && let Some(path) = &args.hot_control
            && let Ok(bytes) = std::fs::read(path)
            && let Ok(text) = core::str::from_utf8(&bytes)
            && let Ok(next) = rune_json::parse_owned(text)
            && next != command
        {
            command = next;
            if command["quit"] == true { break; }
            if let Some(pause) = command["pause"].as_bool() { paused = pause; fixed = Some(0.0); }
            if let Some(step) = command["step"].as_f64() { fixed = Some(step.clamp(0.0, 10.0)); }
            control_input_core(core, app, &command);
            requested = true;
        }
        let timer_due = core.wake_deadline().is_some_and(|deadline| deadline <= core.clock + elapsed);
        if !first && !requested && !core.frame.hot().unwrap().pending() && (paused || (!woken && !core.animating && !timer_due)) {
            // Paused/idle sessions must not compete with their own patch compiler.
            if !paused { core.clock += elapsed; }
            let timeout = hot_wait_timeout(core, paused, has_control, 0.0, Duration::ZERO);
            match wait_for_hot_wake(sleep, timeout) {
                HotWake::Woken => woken = true,
                HotWake::TimedOut => woken = false,
                HotWake::Disconnected => break,
            }
            continue;
        }
        let before = core.frame.hot().unwrap().seen;
        match fixed {
            Some(dt) => { core.frame(app, dt); }
            None => { crate::frame::clock::advance_by_core(core, app, elapsed); }
        }
        let generation = core.frame.hot().unwrap().seen;
        if first || requested || before != generation {
            if renderer.srgb_blend() != core.srgb_blend() {
                let format = if core.srgb_blend() { OFFSCREEN_FORMAT } else { OFFSCREEN_FORMAT_LINEAR };
                crate::window::rebuild_renderer_core(&gpu.device, &mut renderer, format, core);
                target = Offscreen::with_format(&gpu.device, w, h, format);
            }
            renderer.upload_images(&gpu.device, &gpu.queue, &mut core.images);
            #[cfg(feature = "native-surface")]
            renderer.prepare_surfaces(&gpu.device, &gpu.queue, &core.surfaces, (w, h));
            renderer.set_fade_stops(core.fade_stops());
            renderer.set_dither(core.dither());
            renderer.set_element_shaders(core.element_shaders());
            renderer.set_layer_masks(core.layer_masks());
            renderer.set_layer_motion_blurs(core.layer_motion_blurs());
            renderer.set_layer_scroll_fade_blurs(core.layer_scroll_fade_blurs());
            renderer.set_layer_drop_shadows(core.layer_drop_shadows());
            renderer.set_layer_render_effects(core.layer_render_effects());
            renderer.set_presence_blur_cohort(core.presence_blur_cohort());
            renderer.set_backdrop_filters(core.backdrop_filters());
            renderer.set_effect_backdrops(core.effect_backdrops());
            renderer.set_spatial_nodes(core.spatial_nodes());
            renderer.prepare_ui(&gpu.device, &gpu.queue, &mut core.text.atlas, &core.instances, (w, h));
            let mut enc = gpu.device.create_command_encoder(&Default::default());
            renderer.draw(&mut enc, &target.view, core.clear_color_for([w as f32, h as f32]));
            target.copy(&mut enc);
            renderer.submit(&gpu.queue, enc);
            let pixels = target.read(&gpu.device);
            let pixels_ns = u64::try_from(crate::time::system_now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos()).unwrap_or(u64::MAX);
            let mut tree = tree_json_core(core, core.clock);
            let scrolls: Vec<Value> = core.hot_scrolls().into_iter().map(|(k, v)| json!([k, v])).collect();
            let motion: Vec<Value> = core.hot_motion().into_iter().map(|(k, a, b)| json!([k, a, b])).collect();
            tree["hot"] = json!({"generation": generation, "pid": std::process::id(), "state": state_addr, "request": &command["id"], "pixels_ns": pixels_ns, "scrolls": scrolls, "motion": motion});
            crate::tooling::apply_tree_hook(&mut tree);
            crate::tooling::sanitize_non_finite(&mut tree);
            match publish_snapshot(png, &pixels, &tree, (w, h)) {
                Ok(()) => {
                    use std::io::Write as _;
                    println!("rune-hot-pixels {}", tree["hot"]);
                    std::io::stdout().flush().ok();
                }
                Err(error) => eprintln!("rune-hot: could not publish {}: {error}", png.display()),
            }
            first = false;
        }
        if core.frame.hot().unwrap().pending() {
            woken = drain_wakes(sleep);
            continue;
        }
        // Without `--hot-control`, wait directly on the wake channel (or the next timer deadline)
        // so paused/idle sessions emit 0 Hz wakeups; `rune-devtools` has no filesystem watcher
        // dependency, so `--hot-control` keeps a bounded 16 ms poll cadence.
        let step_elapsed = if paused || core.animating {
            0.0
        } else {
            (crate::time::now() - previous).as_secs_f64()
        };
        let timeout = hot_wait_timeout(core, paused, has_control, step_elapsed, HOT_FRAME_INTERVAL);
        match wait_for_hot_wake(sleep, timeout) {
            HotWake::Woken => woken = true,
            HotWake::TimedOut => woken = false,
            HotWake::Disconnected => break,
        }
    }
}
