//! Browser driver for lazily loading the `[data-rune-a11y]` DOM mirror from a split Wasm chunk.
//!
//! Under `web-a11y-split` + `--cfg rune_wasm_split` on `wasm32-unknown-unknown`, emits a
//! `.rune_split_points` boundary named `rune-a11y-mirror` whose entry registers the mirror's
//! `HookSlot` table, holds `[data-rune-static]` until the first mirror flush, and triggers the
//! chunk load after the first `runepresent` (or sooner on consumer demand / document mode).
//! In all other builds, registers the mirror hooks eagerly with zero extra state or JS imports.

#[cfg(all(
    target_arch = "wasm32",
    target_os = "unknown",
    rune_wasm_split,
    feature = "web-a11y-split",
))]
mod imp {
    use std::cell::RefCell;
    use std::rc::Weak;
    use std::sync::Arc;

    use wasm_bindgen::{JsValue, prelude::wasm_bindgen};

    use crate::platform::web::{Running, Window, panic_hook};
    use crate::platform::web_math::a11y_split::{
        CHUNK_NAME, Effect, Event, State, should_request_on_deferred_flush, step,
    };

    #[wasm_bindgen(module = "/src/platform/web/bridge.js")]
    extern "C" {
        #[wasm_bindgen(js_name = holdStaticForA11y)]
        fn hold_static_for_a11y(handle: &JsValue, hold: bool);
    }

    const SECTION_ENTRY: &[u8; 55] = b"__rune_split_impl_rune_a11y_mirror_v1\trune-a11y-mirror\n";

    #[allow(unsafe_code)]
    const _: () = {
        #[used]
        #[unsafe(link_section = ".rune_split_points")]
        static __RUNE_SPLIT_POINT: [u8; 55] = *SECTION_ENTRY;
        #[used]
        #[unsafe(export_name = "__rune_split_guard_rune_a11y_mirror_v1")]
        static __RUNE_SPLIT_UNIQUE_GUARD: u8 = 0;
    };

    /// Split-chunk entrypoint populating the web accessibility mirror `HookSlot`.
    ///
    /// # Safety
    /// Must only be invoked by `crate::split::loader::__call_sync_split::<()>` with a valid,
    /// non-null, aligned `MaybeUninit<()>` out-pointer after the `rune-a11y-mirror` chunk loads.
    #[doc(hidden)]
    #[allow(unsafe_code, dead_code)]
    #[inline(never)]
    #[unsafe(export_name = "__rune_split_impl_rune_a11y_mirror_v1")]
    pub unsafe extern "C" fn __rune_split_impl_rune_a11y_mirror_v1(
        out: *mut core::ffi::c_void,
    ) -> *mut core::ffi::c_void {
        crate::runtime::web_a11y::hook::register_mirror_hooks();
        // SAFETY: caller provides an exclusively writable `MaybeUninit<()>` slot.
        unsafe {
            out.cast::<()>().write(());
        }
        core::ptr::null_mut()
    }

    async fn load_mirror_chunk() -> Result<(), crate::split::SplitError> {
        #[allow(unsafe_code)]
        // SAFETY: `__rune_split_impl_rune_a11y_mirror_v1` is the matching zero-arg `()` split
        // entrypoint registered in `.rune_split_points` under `CHUNK_NAME`.
        let fut = unsafe {
            crate::split::loader::__call_sync_split::<()>(CHUNK_NAME, {
                unsafe extern "C" {
                    #[link_name = "__rune_split_impl_rune_a11y_mirror_v1"]
                    fn __rune_split_import(
                        args: *mut core::ffi::c_void,
                    ) -> *mut core::ffi::c_void;
                }
                __rune_split_import
            })
        };
        fut.await
    }

    struct Waiter {
        running: Weak<RefCell<Option<Running>>>,
        window: Arc<Window>,
    }

    struct Host {
        state: State,
        waiters: Vec<Waiter>,
    }

    impl Host {
        const fn new() -> Self {
            Self { state: State::Idle, waiters: Vec::new() }
        }

        fn enqueue(&mut self, running: &Weak<RefCell<Option<Running>>>, window: &Arc<Window>) {
            self.waiters.retain(|w| w.running.strong_count() > 0);
            if !self.waiters.iter().any(|w| Weak::ptr_eq(&w.running, running)) {
                self.waiters.push(Waiter { running: running.clone(), window: window.clone() });
            }
        }
    }

    thread_local! {
        static HOST: RefCell<Host> = const { RefCell::new(Host::new()) };
    }

    fn request_load(
        running: &Weak<RefCell<Option<Running>>>,
        window: &Arc<Window>,
        retry: bool,
    ) {
        if panic_hook::is_panicked() || crate::runtime::web_a11y::hook::is_mirror_registered() {
            return;
        }
        let start = HOST.with(|cell| {
            let Ok(mut host) = cell.try_borrow_mut() else {
                return false;
            };
            let mut start = false;
            for effect in step(&mut host.state, Event::Request { retry }) {
                match effect {
                    Effect::EnqueueWaiter => host.enqueue(running, window),
                    Effect::StartLoad => start = true,
                    Effect::FlushWaiters | Effect::ClearWaiters => host.waiters.clear(),
                }
            }
            start
        });
        if !start {
            return;
        }
        rune_core::web_promise::spawn_local(async move {
            match load_mirror_chunk().await {
                Ok(()) => finish_load(Event::Loaded),
                Err(err) => {
                    web_sys::console::warn_1(
                        &format!("rune: failed to load {CHUNK_NAME} chunk: {err}").into(),
                    );
                    finish_load(Event::Failed { retryable: err.is_retryable() });
                }
            }
        });
    }

    fn finish_load(event: Event) {
        let to_flush = HOST.with(|cell| {
            let Ok(mut host) = cell.try_borrow_mut() else {
                return Vec::new();
            };
            let mut flush = Vec::new();
            for effect in step(&mut host.state, event) {
                match effect {
                    Effect::FlushWaiters => flush = std::mem::take(&mut host.waiters),
                    Effect::ClearWaiters => host.waiters.clear(),
                    Effect::EnqueueWaiter | Effect::StartLoad => {}
                }
            }
            flush
        });
        for waiter in to_flush {
            if panic_hook::is_panicked() {
                return;
            }
            let Some(running) = waiter.running.upgrade() else {
                continue;
            };
            let _web_turn = rune_window::platform::web::enter_web_external_turn();
            let Ok(mut slot) = running.try_borrow_mut() else {
                waiter.window.request_redraw();
                continue;
            };
            if let Some(r) = slot.as_mut() {
                let _ = panic_hook::run_with_island_recovery(
                    r,
                    &waiter.window,
                    crate::PanicPhase::Handler,
                    |r| r.on_a11y_mirror_loaded(),
                );
            }
        }
    }

    /// Per-bridge tracking for the deferred `rune-a11y-mirror` split chunk.
    pub(in super::super) struct BridgeSplit {
        running: Weak<RefCell<Option<Running>>>,
        pub(in super::super) static_held: bool,
        pub(in super::super) flush_pending: bool,
    }

    impl BridgeSplit {
        pub(in super::super) fn new(
            handle: &JsValue,
            running: Weak<RefCell<Option<Running>>>,
            window: &Arc<Window>,
            document: bool,
        ) -> Self {
            if crate::runtime::web_a11y::hook::is_mirror_registered() {
                return Self { running, static_held: false, flush_pending: false };
            }
            hold_static_for_a11y(handle, true);
            if document {
                request_load(&running, window, false);
            }
            Self { running, static_held: true, flush_pending: false }
        }

        pub(in super::super) fn on_presented(&self, window: &Arc<Window>) {
            request_load(&self.running, window, false);
        }

        pub(in super::super) fn on_deferred_flush(
            &mut self,
            window: &Arc<Window>,
            presented: bool,
            demanded: bool,
            document: bool,
        ) {
            self.flush_pending = true;
            if should_request_on_deferred_flush(presented, demanded, document) {
                request_load(&self.running, window, demanded);
            }
        }

        pub(in super::super) fn on_flushed(&mut self, handle: &JsValue, sent_patch: bool) {
            self.flush_pending = false;
            if self.static_held {
                self.static_held = false;
                if !sent_patch {
                    hold_static_for_a11y(handle, false);
                }
            }
        }
    }

    pub(in super::super) fn shutdown() {
        let _dropped = HOST.with(|cell| {
            let Ok(mut host) = cell.try_borrow_mut() else {
                return Vec::new();
            };
            let _ = step(&mut host.state, Event::Shutdown);
            std::mem::take(&mut host.waiters)
        });
    }
}

#[cfg(not(all(
    target_arch = "wasm32",
    target_os = "unknown",
    rune_wasm_split,
    feature = "web-a11y-split",
)))]
mod imp {
    use std::cell::RefCell;
    use std::rc::Weak;
    use std::sync::Arc;

    use wasm_bindgen::JsValue;

    use crate::platform::web::{Running, Window};

    /// Zero-sized eager-registration handle used outside `web-a11y-split` `--split` builds.
    pub(in super::super) struct BridgeSplit;

    impl BridgeSplit {
        #[inline]
        pub(in super::super) fn new(
            _handle: &JsValue,
            _running: Weak<RefCell<Option<Running>>>,
            _window: &Arc<Window>,
            _document: bool,
        ) -> Self {
            crate::runtime::web_a11y::hook::register_mirror_hooks();
            Self
        }

        #[inline(always)]
        pub(in super::super) fn on_presented(&self, _window: &Arc<Window>) {}

        #[inline(always)]
        pub(in super::super) fn on_deferred_flush(
            &mut self,
            _window: &Arc<Window>,
            _presented: bool,
            _demanded: bool,
            _document: bool,
        ) {
        }

        #[inline(always)]
        pub(in super::super) fn on_flushed(&mut self, _handle: &JsValue, _sent_patch: bool) {}
    }

    #[inline(always)]
    pub(in super::super) fn shutdown() {}
}

pub(super) use imp::{BridgeSplit, shutdown};
