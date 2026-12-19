//! Whether interaction timing runs, read once from the environment, and where it sends.
//!
//! On when `RUNE_PERF=1`, or (in debug builds and release builds with Rune's `tooling` feature)
//! when `OTEL_EXPORTER_OTLP_ENDPOINT` names a loopback address (a developer's local collector).
//! `RUNE_PERF=0` turns it off over either. A headless run turns on only for `RUNE_PERF=1`, so
//! agents' snapshots and tests don't send. Release builds without `tooling` ignore an ambient
//! `OTEL_EXPORTER_OTLP_ENDPOINT` unless `RUNE_PERF=1` is set.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::OnceLock;

/// Where `RUNE_PERF=1` sends when no loopback endpoint is set: a local OTLP/HTTP collector.
#[doc(hidden)] pub const DEFAULT_ENDPOINT: &str = "127.0.0.1:27686";

const UNKNOWN: u8 = 0;
const OFF: u8 = 1;
const ON: u8 = 2;

static STATE: AtomicU8 = AtomicU8::new(UNKNOWN);
static ENDPOINT: OnceLock<Option<SocketAddr>> = OnceLock::new();

#[cfg(not(target_arch = "wasm32"))]
rune_core::tls::thread_local! {
    static SCOPED_HEADLESS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Keeps a scoped headless `try_run*` from latching the process-wide timing gate `STATE`.
#[cfg_attr(any(target_arch = "wasm32", not(any(feature = "tooling", all(debug_assertions, feature = "json")))), allow(dead_code))]
#[must_use = "hold the guard for the duration of the scoped headless run"]
#[doc(hidden)] pub struct HeadlessGateGuard {
    #[cfg(not(target_arch = "wasm32"))]
    prev: bool,
}

#[cfg_attr(any(target_arch = "wasm32", not(any(feature = "tooling", all(debug_assertions, feature = "json")))), allow(dead_code))]
impl HeadlessGateGuard {
    #[doc(hidden)] pub fn enter() -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        { Self { prev: SCOPED_HEADLESS.with(|slot| slot.replace(true)) } }
        #[cfg(target_arch = "wasm32")]
        { Self {} }
    }
}

impl Drop for HeadlessGateGuard {
    fn drop(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        SCOPED_HEADLESS.with(|slot| slot.set(self.prev));
    }
}

fn env_perf() -> Option<&'static str> {
    static VALUE: OnceLock<Option<Box<str>>> = OnceLock::new();
    VALUE
        .get_or_init(|| rune_core::env::var("RUNE_PERF").map(String::into_boxed_str))
        .as_deref()
}

fn env_otel() -> Option<&'static str> {
    static VALUE: OnceLock<Option<Box<str>>> = OnceLock::new();
    VALUE
        .get_or_init(|| {
            rune_core::env::var("OTEL_EXPORTER_OTLP_ENDPOINT").map(String::into_boxed_str)
        })
        .as_deref()
}

#[inline(always)]
#[doc(hidden)] pub fn on() -> bool {
    #[cfg(target_arch = "wasm32")]
    return false;
    #[cfg(all(not(target_arch = "wasm32"), any(test, feature = "test-hooks")))]
    return FORCED.get();
    #[cfg(all(not(target_arch = "wasm32"), not(any(test, feature = "test-hooks"))))]
    {
        if SCOPED_HEADLESS.with(std::cell::Cell::get) {
            return env_perf().map(str::trim) == Some("1");
        }
        match STATE.load(Ordering::Relaxed) {
            ON => true,
            OFF => false,
            _ => decide(false),
        }
    }
}

/// A headless run: on only for an explicit `RUNE_PERF=1`.
#[doc(hidden)] pub fn headless() {
    #[cfg(not(target_arch = "wasm32"))]
    if SCOPED_HEADLESS.with(std::cell::Cell::get) {
        if env_perf().map(str::trim) == Some("1") {
            ENDPOINT.get_or_init(|| endpoint(env_otel()));
        }
        return;
    }
    decide(true);
}

#[cold]
fn decide(headless: bool) -> bool {
    let perf = env_perf();
    let ambient = crate::tooling::dev_tooling_enabled();
    let otel = (ambient || perf.map(str::trim) == Some("1"))
        .then(env_otel)
        .flatten();
    let on = !cfg!(any(test, feature = "test-hooks")) && !cfg!(target_arch = "wasm32") && wanted(perf, otel, headless, ambient);
    if on { ENDPOINT.get_or_init(|| endpoint(otel)); }
    STATE.store(if on { ON } else { OFF }, Ordering::Relaxed);
    on
}

/// Whether the settings turn timing on.
#[doc(hidden)] pub fn wanted(perf: Option<&str>, otel: Option<&str>, headless: bool, ambient_otel: bool) -> bool {
    match perf.map(str::trim) {
        Some("0") => false,
        Some("1") => true,
        _ => ambient_otel && !headless && otel.and_then(loopback).is_some(),
    }
}

/// Where spans go: the loopback endpoint set, else [`DEFAULT_ENDPOINT`].
#[doc(hidden)] pub fn endpoint(otel: Option<&str>) -> Option<SocketAddr> {
    otel.and_then(loopback).or_else(|| DEFAULT_ENDPOINT.parse().ok())
}

/// `http://host:port[/path]` or `host:port` on loopback; anything else is `None`.
#[doc(hidden)] pub fn loopback(setting: &str) -> Option<SocketAddr> {
    let rest = setting.trim();
    let rest = rest.strip_prefix("http://").unwrap_or(rest);
    let host = rest.split('/').next()?.replace("localhost", "127.0.0.1");
    host.parse::<SocketAddr>().ok().filter(|a| a.ip().is_loopback())
}

/// The collector, once timing is on.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn collector() -> Option<SocketAddr> { ENDPOINT.get().copied().flatten() }

#[cfg(any(test, feature = "test-hooks"))]
rune_core::tls::thread_local! {
    static FORCED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Turns timing on for this test thread, sending nowhere.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn force_on() { FORCED.set(true); }
