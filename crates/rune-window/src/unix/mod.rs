//! Native Linux and BSD windowing backend (Wayland and X11).
//!
//! Connects directly to Wayland (`wayland-client` + `wayland-protocols`) and/or X11 (`x11rb` +
//! optional `rune-unix` XIM) on a single `libc::poll` event loop with a wake pipe and
//! `BinaryHeap` timer queue — zero `smithay-client-toolkit`, zero `calloop`, zero `x11-dl`.

pub(crate) mod backend;
pub(crate) mod io_source;
pub(crate) mod poll_loop;
#[cfg(any(feature = "wayland", feature = "wayland-core"))]
pub mod wayland;
#[cfg(feature = "x11")]
pub mod x11;
pub(crate) mod xcursor;
pub mod xkb;

pub(crate) use self::backend::{
    UnixActiveLoop, UnixDisplayHandle, UnixEventLoop, UnixProxy, UnixWindow,
};

#[cfg(test)]
mod io_source_tests;
#[cfg(test)]
mod tests;

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use crate::dpi::PhysicalSize;
#[cfg(any(feature = "wayland-full", feature = "x11"))]
use crate::event::{DeviceEvent, DeviceId};
use crate::event::WindowEvent;
#[cfg(not(all(any(feature = "wayland", feature = "wayland-core"), feature = "x11")))]
use crate::event_loop::NotSupportedError;
#[cfg(all(any(feature = "wayland", feature = "wayland-core"), feature = "x11"))]
use crate::event_loop::OsError;
use crate::event_loop::{EventLoop, EventLoopError};
use crate::platform::{UnixBackendPreference, UnixEventLoopConfig};
use crate::window::WindowId;

/// Queued backend event waiting to be delivered to [`ApplicationHandler`].
#[derive(Debug)]
pub(crate) enum QueuedEvent {
    Window { window_id: WindowId, event: WindowEvent },
    /// Window event delivered with scoped [`crate::platform::stylus::StylusTelemetry`] so
    /// `WindowEvent` stays unchanged and ordinary mouse/touch events pay zero overhead.
    #[cfg(feature = "wayland-full")]
    WindowWithStylus {
        window_id: WindowId,
        event: WindowEvent,
        stylus: crate::platform::stylus::StylusTelemetry,
    },
    #[cfg(any(feature = "wayland-full", feature = "x11"))]
    Device { device_id: DeviceId, event: DeviceEvent },
    /// Keeps `InnerSizeWriter`'s shared cell alive across `ScaleFactorChanged` delivery so the
    /// event loop can apply any synchronous override before emitting `Resized`.
    ScaleFactorChanged {
        window_id: WindowId,
        scale_factor: f64,
        size_cell: Arc<Mutex<PhysicalSize<u32>>>,
    },
}

/// FIFO queue of window and raw device events accumulated during protocol dispatch.
#[derive(Debug, Default)]
pub(crate) struct EventSink {
    events: VecDeque<QueuedEvent>,
}

impl EventSink {
    pub(crate) fn new() -> Self {
        Self { events: VecDeque::new() }
    }

    pub(crate) fn push_window_event(&mut self, event: WindowEvent, window_id: WindowId) {
        self.events.push_back(QueuedEvent::Window { window_id, event });
    }

    #[cfg(feature = "wayland-full")]
    pub(crate) fn push_window_event_with_stylus(
        &mut self,
        event: WindowEvent,
        window_id: WindowId,
        stylus: crate::platform::stylus::StylusTelemetry,
    ) {
        self.events.push_back(QueuedEvent::WindowWithStylus { window_id, event, stylus });
    }

    /// Enqueues [`WindowEvent::Resized`] while dropping any earlier superseded queued resize for
    /// `window_id` after the most recent scale-factor or close/destroy barrier for that window.
    #[cfg_attr(not(any(feature = "wayland", feature = "wayland-core")), allow(dead_code))]
    pub(crate) fn push_resized_coalesced(
        &mut self,
        size: PhysicalSize<u32>,
        window_id: WindowId,
    ) {
        let mut stale_idx = None;
        for (idx, queued) in self.events.iter().enumerate().rev() {
            match queued {
                QueuedEvent::Window { window_id: w, event: WindowEvent::Resized(_) }
                    if *w == window_id =>
                {
                    stale_idx = Some(idx);
                    break;
                }
                QueuedEvent::ScaleFactorChanged { window_id: w, .. }
                | QueuedEvent::Window {
                    window_id: w,
                    event: WindowEvent::CloseRequested | WindowEvent::Destroyed,
                } if *w == window_id => {
                    break;
                }
                _ => {}
            }
        }
        if let Some(idx) = stale_idx {
            self.events.remove(idx);
        }
        self.events.push_back(QueuedEvent::Window { window_id, event: WindowEvent::Resized(size) });
    }

    #[cfg(any(feature = "wayland-full", feature = "x11"))]
    pub(crate) fn push_device_event(&mut self, event: DeviceEvent, device_id: DeviceId) {
        self.events.push_back(QueuedEvent::Device { device_id, event });
    }

    pub(crate) fn push_scale_factor_changed(
        &mut self,
        window_id: WindowId,
        scale_factor: f64,
        initial_size: PhysicalSize<u32>,
    ) {
        self.events.push_back(QueuedEvent::ScaleFactorChanged {
            window_id,
            scale_factor,
            size_cell: Arc::new(Mutex::new(initial_size)),
        });
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    pub(crate) fn drain(&mut self) -> std::collections::vec_deque::Drain<'_, QueuedEvent> {
        self.events.drain(..)
    }
}

/// Resolves the desired Unix display server from builder preference and environment overrides.
pub(crate) fn resolve_backend_preference(
    preference: UnixBackendPreference,
) -> UnixBackendPreference {
    if preference != UnixBackendPreference::Auto {
        return preference;
    }
    let env_val = rune_core::env::var("RUNE_UNIX_BACKEND")
        .or_else(|| rune_core::env::var("WINIT_UNIX_BACKEND"));
    match env_val.as_deref().map(str::trim) {
        Some(v) if v.eq_ignore_ascii_case("x11") => UnixBackendPreference::X11,
        Some(v) if v.eq_ignore_ascii_case("wayland") => UnixBackendPreference::Wayland,
        _ => UnixBackendPreference::Auto,
    }
}

/// Builds a native Unix [`EventLoop<T>`] honoring [`UnixEventLoopConfig`] and environment hints.
pub(crate) fn build_event_loop<T: Send + 'static>(
    config: &UnixEventLoopConfig,
) -> Result<EventLoop<T>, EventLoopError> {
    match resolve_backend_preference(config.backend) {
        UnixBackendPreference::Wayland => build_wayland::<T>(),
        UnixBackendPreference::X11 => build_x11::<T>(),
        UnixBackendPreference::Auto => {
            #[cfg(all(any(feature = "wayland", feature = "wayland-core"), feature = "x11"))]
            {
                match wayland::WaylandEventLoop::<T>::new() {
                    Ok(el) => Ok(EventLoop::from_inner(UnixEventLoop::Wayland(el))),
                    Err(wl_err) => {
                        crate::diag_log!(debug, "Wayland connection unavailable ({wl_err}); falling back to X11");
                        x11::X11EventLoop::<T>::new()
                            .map(|el| EventLoop::from_inner(UnixEventLoop::X11(el)))
                            .map_err(|x11_err| {
                                EventLoopError::Os(OsError::new(format!(
                                    "failed to connect to Wayland ({wl_err}) and X11 ({x11_err})"
                                )))
                            })
                    }
                }
            }
            #[cfg(all(any(feature = "wayland", feature = "wayland-core"), not(feature = "x11")))]
            {
                build_wayland::<T>()
            }
            #[cfg(all(not(any(feature = "wayland", feature = "wayland-core")), feature = "x11"))]
            {
                build_x11::<T>()
            }
        }
    }
}

fn build_wayland<T: Send + 'static>() -> Result<EventLoop<T>, EventLoopError> {
    #[cfg(any(feature = "wayland", feature = "wayland-core"))]
    {
        wayland::WaylandEventLoop::<T>::new()
            .map(|el| EventLoop::from_inner(UnixEventLoop::Wayland(el)))
    }
    #[cfg(not(any(feature = "wayland", feature = "wayland-core")))]
    {
        Err(EventLoopError::NotSupported(NotSupportedError::with_reason(
            "rune-window was compiled without the `wayland` or `wayland-core` feature",
        )))
    }
}

fn build_x11<T: Send + 'static>() -> Result<EventLoop<T>, EventLoopError> {
    #[cfg(feature = "x11")]
    {
        x11::X11EventLoop::<T>::new()
            .map(|el| EventLoop::from_inner(UnixEventLoop::X11(el)))
    }
    #[cfg(not(feature = "x11"))]
    {
        Err(EventLoopError::NotSupported(NotSupportedError::with_reason(
            "rune-window was compiled without the `x11` feature",
        )))
    }
}