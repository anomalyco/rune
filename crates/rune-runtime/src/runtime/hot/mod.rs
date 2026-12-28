//! Pure hot-reload runtime state, [`Hub`]/[`Session`] coordination, callback-patching helpers,
//! and native `cdylib` slot/library wiring.
//!
//! Native `dlopen` / `LoadLibraryW` hooks are supplied by the host crate via
//! [`register_dlopen_hooks`] so `runtime` stays free of OS dynamic-loader dependencies.

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;
use std::sync::{Mutex, OnceLock};
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub mod library;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub mod slot;
#[doc(hidden)] pub mod state;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub mod ws;

#[cfg(not(target_arch = "wasm32"))]
pub use library::{
    CDYLIB_CONTROL_ENV, CDYLIB_DIR_ENV, HOT_DESCRIPTOR_SYMBOL, HOT_VIEW_SYMBOL, HotDlopenHooks,
    HotLibrary, HotLibraryError, KEEP_GENERATIONS, StagedCdylib, cdylib_extension,
    cleanup_stale_generations, latest_staged_cdylib, parse_shadow_generation,
    register_dlopen_hooks, send_restart_required, shadow_filename, shadow_filename_for,
    take_staged_cdylib,
};
#[cfg(not(target_arch = "wasm32"))]
pub use slot::{
    HOT_ABI_VERSION, HotAbiDescriptor, HotAbiMismatch, HotViewSlot, HotViewTable,
    RUNE_DYLIB_ABI_FINGERPRINT, RUNE_DYLIB_ABI_HASH, ReloadOutcome, dylib_abi_hash,
};

use crate::runtime::Waker;

rune_core::tls::thread_local! {
    static ORIGINAL_ONLY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Runs `f` with views built by their startup code, skipping the patch table: the fallback
/// after a patched view, or a row it built, panicked.
#[doc(hidden)] pub fn original_only<R>(f: impl FnOnce() -> R) -> R {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            ORIGINAL_ONLY.set(self.0);
        }
    }
    let _reset = Reset(ORIGINAL_ONLY.replace(true));
    f()
}

/// Whether views run as built at startup, inside [`original_only`].
#[doc(hidden)] pub fn originals_only() -> bool {
    ORIGINAL_ONLY.get()
}

/// Reuses one callback argument across a patched call and its startup fallback if the patched
/// body panics:
/// - `&mut T` reborrows for the patched attempt and hands the same mutable reference to the fallback;
/// - any `T: Clone` (`Copy` values, shared references, or owned `Clone` types such as
///   [`crate::FieldMenuRequest`]) clones for the patched attempt and moves the original into the
///   fallback on panic.
///
/// Inherent methods on `HotArg<&mut T>` take precedence over [`HotCloneArg`] via method
/// resolution, without `unsafe` or specialization.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub struct HotArg<T>(#[doc(hidden)] pub T);

#[cfg(not(target_arch = "wasm32"))]
impl<'a, T: ?Sized> HotArg<&'a mut T> {
    #[inline(always)]
    #[doc(hidden)] pub fn attempt(&mut self) -> &mut T {
        self.0
    }

    #[inline(always)]
    #[doc(hidden)] pub fn fallback(self) -> &'a mut T {
        self.0
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub trait HotCloneArg {
    type Output;
    fn attempt(&mut self) -> Self::Output;
    fn fallback(self) -> Self::Output;
}

#[cfg(not(target_arch = "wasm32"))]
impl<T: Clone> HotCloneArg for HotArg<T> {
    type Output = T;

    #[inline(always)]
    fn attempt(&mut self) -> T {
        self.0.clone()
    }

    #[inline(always)]
    fn fallback(self) -> T {
        self.0
    }
}

/// Binds arguments against `f`'s parameter types so `&mut` places (such as `self.state`)
/// reborrow automatically before wrapping each argument in [`HotArg`].
#[cfg(not(target_arch = "wasm32"))]
#[inline(always)]
#[doc(hidden)] pub fn wrap_args_1<A0, R>(_: fn(A0) -> R, a0: A0) -> (HotArg<A0>,) {
    (HotArg(a0),)
}

#[cfg(not(target_arch = "wasm32"))]
#[inline(always)]
#[doc(hidden)] pub fn wrap_args_2<A0, A1, R>(
    _: fn(A0, A1) -> R,
    a0: A0,
    a1: A1,
) -> (HotArg<A0>, HotArg<A1>) {
    (HotArg(a0), HotArg(a1))
}

#[cfg(not(target_arch = "wasm32"))]
#[inline(always)]
#[doc(hidden)] pub fn wrap_args_3<A0, A1, A2, R>(
    _: fn(A0, A1, A2) -> R,
    a0: A0,
    a1: A1,
    a2: A2,
) -> (HotArg<A0>, HotArg<A1>, HotArg<A2>) {
    (HotArg(a0), HotArg(a1), HotArg(a2))
}

/// Calls `f` through the patch table; if the patched code panics, calls the startup `f` once
/// instead, as a panicking view renders the original. Side effects of the panicked call stay.
///
/// Each argument expression is evaluated once into a [`HotArg`] so owned non-`Copy` `Clone`
/// arguments (such as [`crate::FieldMenuRequest`]) work alongside `&mut T` and `Copy` arguments.
#[cfg(not(target_arch = "wasm32"))]
#[macro_export]
#[doc(hidden)]
macro_rules! patched_or_original {
    ($what:literal, $f:expr, $a0:expr $(,)?) => {
        $crate::runtime::hot::patched_or_original!(@invoke $what, $f, wrap_args_1, (a0), ($a0))
    };
    ($what:literal, $f:expr, $a0:expr, $a1:expr $(,)?) => {
        $crate::runtime::hot::patched_or_original!(@invoke $what, $f, wrap_args_2, (a0, a1), ($a0, $a1))
    };
    ($what:literal, $f:expr, $a0:expr, $a1:expr, $a2:expr $(,)?) => {
        $crate::runtime::hot::patched_or_original!(@invoke $what, $f, wrap_args_3, (a0, a1, a2), ($a0, $a1, $a2))
    };
    (@invoke $what:literal, $f:expr, $wrap:ident, ($($id:ident),+), ($($arg:expr),+)) => {{
        use $crate::runtime::hot::HotCloneArg as _;
        $crate::runtime::hot::HotArg(()).attempt();
        let f = $f;
        let ($(mut $id,)+) = $crate::runtime::hot::$wrap(f, $($arg),+);
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            $crate::runtime::hot::subsecond::HotFn::current(f).call(($($id.attempt(),)+))
        })) {
            Ok(value) => value,
            Err(_) => {
                eprintln!(concat!("rune-hot: patched ", $what, " panicked; calling the original"));
                f($($id.fallback()),+)
            }
        }
    }};
}

/// Direct call on `wasm32`, where `subsecond` jump-table patching is not used (web live reload
/// uses `scripts/web-build.sh --dev --watch` module and cold split-chunk swaps instead).
#[cfg(target_arch = "wasm32")]
#[macro_export]
#[doc(hidden)]
macro_rules! patched_or_original {
    ($what:literal, $f:expr, $($arg:expr),+ $(,)?) => {
        ($f)($($arg),+)
    };
}

#[allow(unused_imports)]
#[doc(hidden)]
pub use crate::patched_or_original;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub use subsecond;

#[doc(hidden)] pub static ENABLED: AtomicBool = AtomicBool::new(false);

#[doc(hidden)] pub fn enable() {
    assert!(
        std::env::var_os("RUNE_DEV_GUARDED").is_some(),
        "use scripts/rune-dev: unguarded Rust patches can change live state layouts"
    );
    if let Some(path) = std::env::var_os("RUNE_HOT_PARK") {
        // Desk mode: another Mac runs this binary. The build Mac's copy only reports where dx
        // built it, and exits before it can connect and take the patches meant for the desk.
        let Ok(exe) = std::env::current_exe() else {
            eprintln!("rune-hot: cannot name this binary; the desk Mac has nothing to run");
            std::process::exit(1);
        };
        if let Err(error) = atomic_write(Path::new(&path), exe.as_os_str().as_encoded_bytes()) {
            eprintln!(
                "rune-hot: could not park {} at {}: {error}",
                exe.display(),
                path.to_string_lossy()
            );
            std::process::exit(1);
        }
        eprintln!("rune-hot: parked {}; the desk Mac runs it", exe.display());
        std::process::exit(0);
    }
    ENABLED.store(true, Ordering::Release);
}

/// `RUNE_HOT=1` enables live editing like `--hot`, for apps that keep their argv from Rune.
#[doc(hidden)] pub fn enable_from_env() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        if std::env::var_os("RUNE_HOT").is_some_and(|v| v == "1") {
            enable();
        }
    });
}

pub fn enabled() -> bool {
    enable_from_env();
    ENABLED.load(Ordering::Acquire)
}

/// One devserver connection per process: dx patches for the last pid and ASLR base that
/// connected, and every connection would apply each patch again. Windows share it.
#[derive(Default)]
#[doc(hidden)] pub struct Hub {
    #[doc(hidden)] pub generation: AtomicU64,
    next: AtomicU64,
    wakers: Mutex<Vec<(u64, Waker)>>,
}

impl Hub {
    #[doc(hidden)] pub fn patched(&self) {
        self.generation.fetch_add(1, Ordering::Release);
        let wakers: Vec<Waker> = self
            .wakers
            .lock()
            .unwrap()
            .iter()
            .map(|(_, w)| w.clone())
            .collect();
        for wake in wakers {
            wake();
        }
    }
}

#[doc(hidden)] pub fn hub() -> &'static Hub {
    static HUB: OnceLock<Hub> = OnceLock::new();
    let mut fresh = false;
    let hub = HUB.get_or_init(|| {
        fresh = true;
        Hub::default()
    });
    if fresh {
        #[cfg(not(target_arch = "wasm32"))]
        subsecond::register_handler(Arc::new(|| hub.patched()));
        connect(hub);
    }
    hub
}

#[allow(unsafe_code)]
#[doc(hidden)] pub fn connect(hub: &'static Hub) {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = hub;
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if library::connect_cdylib_listener(hub) {
            return;
        }
        let var = rune_core::env::var;
        let Some(addr) = var("DIOXUS_DEVSERVER_IP")
            .zip(var("DIOXUS_DEVSERVER_PORT"))
            .and_then(|(ip, port)| {
                Some(std::net::SocketAddr::new(
                    ip.parse().ok()?,
                    port.parse().ok()?,
                ))
            })
        else {
            eprintln!(
                "rune-hot: DIOXUS_DEVSERVER_IP/PORT are unset; edits will not patch (use scripts/rune-dev)"
            );
            return;
        };
        if !addr.ip().is_loopback() {
            eprintln!(
                "rune-hot: refusing non-loopback devserver address {addr}; edits will not patch"
            );
            return;
        }
        let stream = match std::net::TcpStream::connect_timeout(&addr, Duration::from_secs(3)) {
            Ok(stream) => stream,
            Err(error) => {
                eprintln!("rune-hot: no devserver at {addr} ({error}); edits will not patch");
                return;
            }
        };
        let build_id = var("DIOXUS_BUILD_ID")
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        let pid = std::process::id();
        ws::spawn_devserver_listener(
            stream,
            addr,
            subsecond::aslr_reference(),
            build_id,
            pid,
            move |table| {
                let lib = table.lib.clone();
                // SAFETY: rune-dev's guard admits only edits that keep every type, static and
                // signature; the patch was linked against this binary's ASLR reference.
                if let Err(error) = unsafe { subsecond::apply_patch(table) } {
                    eprintln!("rune-hot: patch {} did not load: {error}", lib.display());
                }
            },
        );
    }
}

#[doc(hidden)] pub struct Session {
    #[doc(hidden)] pub hub: &'static Hub,
    #[doc(hidden)] pub id: u64,
    #[doc(hidden)] pub seen: u64,
}

impl Session {
    #[doc(hidden)] pub fn connect(wake: Waker) -> Self {
        Self::join(hub(), wake)
    }

    #[doc(hidden)] pub fn join(hub: &'static Hub, wake: Waker) -> Self {
        let id = hub.next.fetch_add(1, Ordering::Relaxed);
        hub.wakers.lock().unwrap().push((id, wake));
        Self {
            hub,
            id,
            seen: hub.generation.load(Ordering::Acquire),
        }
    }

    #[doc(hidden)] pub fn changed(&mut self) -> bool {
        let next = self.hub.generation.load(Ordering::Acquire);
        let changed = next != self.seen;
        self.seen = next;
        changed
    }

    #[doc(hidden)] pub fn pending(&self) -> bool {
        self.hub.generation.load(Ordering::Acquire) != self.seen
    }

    /// Moves this session, waker and all, to a test's own hub, so a test patch reaches only it.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn move_to(&mut self, hub: &'static Hub) {
        let wake = {
            let mut wakers = self.hub.wakers.lock().unwrap();
            let at = wakers.iter().position(|(id, _)| *id == self.id).unwrap();
            wakers.remove(at).1
        };
        *self = Self::join(hub, wake);
    }
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn enable_for_tests() {
    ENABLED.store(true, Ordering::Release);
}

impl Drop for Session {
    fn drop(&mut self) {
        self.hub
            .wakers
            .lock()
            .unwrap()
            .retain(|(id, _)| *id != self.id);
    }
}

/// Writes `bytes` to `path` through a unique sibling temporary file, so a reader sees all of it or none.
#[doc(hidden)] pub fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    rune_core::fs::write_atomic_nosync(path, bytes)
}
