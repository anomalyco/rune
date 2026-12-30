//! Metadata, CPU-pixel release, and on-demand async re-decode state for still images loaded with
//! [`crate::ImageLimits::with_gpu_only`].

use std::sync::{Arc, Mutex, Weak};

use crate::image::Input;
use crate::place::ImageFilter;
use crate::{ColorGamut, Decoded, ImageLimits, State};

/// Retained re-decode source for a `with_gpu_only(true)` still image: just the `PathBuf` for
/// file loads or shared encoded `Arc<[u8]>` for byte loads (never decoded RGBA bytes).
#[derive(Clone)]
pub(crate) enum ReloadInput {
    Encoded {
        bytes: Arc<[u8]>,
        resize: Option<crate::mips::ResizeTarget>,
        limits: ImageLimits,
    },
    Svg {
        bytes: Arc<[u8]>,
        px: u32,
        limits: ImageLimits,
    },
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    File {
        path: std::path::PathBuf,
        px: u32,
        resize: Option<crate::mips::ResizeTarget>,
        limits: ImageLimits,
    },
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    Url {
        url: String,
        px: u32,
        resize: Option<crate::mips::ResizeTarget>,
        limits: ImageLimits,
    },
}

impl ReloadInput {
    /// Captures a lightweight re-decode source before `input` moves into the initial decode job.
    pub(crate) fn from_input(input: &Input) -> Option<Self> {
        match input {
            Input::EncodedLimited(bytes, limits) if limits.gpu_only() => Some(Self::Encoded {
                bytes: Arc::clone(bytes),
                resize: None,
                limits: **limits,
            }),
            Input::EncodedScaledLimited(bytes, max_px, limits) if limits.gpu_only() => {
                Some(Self::Encoded {
                    bytes: Arc::clone(bytes),
                    resize: Some(crate::mips::ResizeTarget::max_square(*max_px)),
                    limits: **limits,
                })
            }
            Input::EncodedResized(resized) if resized.2.gpu_only() => Some(Self::Encoded {
                bytes: Arc::clone(&resized.0),
                resize: Some(resized.1),
                limits: resized.2,
            }),
            Input::SvgLimited(svg) if svg.2.gpu_only() => Some(Self::Svg {
                bytes: Arc::clone(&svg.0),
                px: svg.1,
                limits: svg.2,
            }),
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            Input::FileLimited(limited) if limited.2.gpu_only() => Some(Self::File {
                path: limited.0.clone(),
                px: limited.1,
                resize: None,
                limits: limited.2,
            }),
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            Input::FileScaled(scaled) if scaled.2.gpu_only() => Some(Self::File {
                path: scaled.0.clone(),
                px: scaled.1,
                resize: Some(crate::mips::ResizeTarget::max_square(scaled.1)),
                limits: scaled.2,
            }),
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            Input::FileResized(resized) if resized.2.gpu_only() => Some(Self::File {
                path: resized.0.clone(),
                px: resized.1.max_px(),
                resize: Some(resized.1),
                limits: resized.2,
            }),
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            Input::UrlLimited(limited) if limited.2.gpu_only() => Some(Self::Url {
                url: limited.0.clone(),
                px: limited.1,
                resize: None,
                limits: limited.2,
            }),
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            Input::UrlScaled(scaled) if scaled.2.gpu_only() => Some(Self::Url {
                url: scaled.0.clone(),
                px: scaled.1,
                resize: Some(crate::mips::ResizeTarget::max_square(scaled.1)),
                limits: scaled.2,
            }),
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            Input::UrlResized(resized) if resized.2.gpu_only() => Some(Self::Url {
                url: resized.0.clone(),
                px: resized.1.max_px(),
                resize: Some(resized.1),
                limits: resized.2,
            }),
            _ => None,
        }
    }

    pub(crate) fn into_input(self) -> Input {
        match self {
            Self::Encoded { bytes, resize: None, limits } => {
                Input::EncodedLimited(bytes, Box::new(limits))
            }
            Self::Encoded { bytes, resize: Some(target), limits } if target.preserve_intrinsic => {
                Input::EncodedResized(Box::new((bytes, target, limits)))
            }
            Self::Encoded { bytes, resize: Some(target), limits } => {
                Input::EncodedScaledLimited(bytes, target.max_px(), Box::new(limits))
            }
            Self::Svg { bytes, px, limits } => {
                Input::SvgLimited(Box::new((bytes, px, limits)))
            }
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            Self::File { path, px, resize: None, limits } => {
                Input::FileLimited(Box::new((path, px, limits)))
            }
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            Self::File { path, resize: Some(target), limits, .. } if target.preserve_intrinsic => {
                Input::FileResized(Box::new((path, target, limits)))
            }
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            Self::File { path, resize: Some(target), limits, .. } => {
                Input::FileScaled(Box::new((path, target.max_px(), limits)))
            }
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            Self::Url { url, px, resize: None, limits } => {
                Input::UrlLimited(Box::new((url, px, limits)))
            }
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            Self::Url { url, resize: Some(target), limits, .. } if target.preserve_intrinsic => {
                Input::UrlResized(Box::new((url, target, limits)))
            }
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            Self::Url { url, resize: Some(target), limits, .. } => {
                Input::UrlScaled(Box::new((url, target.max_px(), limits)))
            }
        }
    }
}

pub(crate) struct ReloadSpec {
    pub(crate) input: ReloadInput,
    pub(crate) svg_fonts: crate::cache::SvgFontSnapshot,
    pub(crate) waker: rune_core::Waker,
}

/// Immutable image metadata kept resident after a `with_gpu_only(true)` still image drops its
/// CPU pixel buffers.
#[derive(Clone, Copy, Debug)]
pub(crate) struct GpuOnlyMeta {
    pub(crate) size: [u32; 2],
    pub(crate) intrinsic: Option<[f32; 2]>,
    pub(crate) gamut: ColorGamut,
    pub(crate) opaque: bool,
    pub(crate) single_level: bool,
    pub(crate) block: Option<crate::blocks::BlockGpuOnlyMeta>,
}

impl GpuOnlyMeta {
    pub(crate) fn from_decoded(decoded: &Decoded) -> Self {
        Self {
            size: decoded.size().unwrap_or([0, 0]),
            intrinsic: decoded.intrinsic,
            gamut: decoded.gamut,
            opaque: decoded.opaque,
            single_level: decoded.blocks.as_deref().map_or_else(
                || decoded.mips.is_single_level(),
                |b| b.mip_count() <= 1,
            ),
            block: decoded.blocks.as_deref().map(crate::blocks::BlockMipChain::gpu_only_meta),
        }
    }

    pub(crate) fn mip_count(self) -> usize {
        if let Some(block) = self.block {
            return block.mip_count;
        }
        if self.size[0] == 0 || self.size[1] == 0 {
            0
        } else if self.single_level {
            1
        } else {
            crate::mips::mip_count_for(self.size[0], self.size[1])
        }
    }

    pub(crate) fn pick_level(
        self,
        drawn: [f32; 2],
        filter: ImageFilter,
        limit: u32,
    ) -> (usize, u32, u32) {
        if let Some(block) = self.block {
            return block.pick_level(self.size, drawn, filter, limit);
        }
        if self.single_level {
            (0, self.size[0], self.size[1])
        } else {
            crate::mips::pick_mip_level_for_size(self.size[0], self.size[1], drawn, filter, limit)
        }
    }
}

struct GpuOnlyState {
    decoded: Option<Arc<Decoded>>,
    reloading: bool,
    /// Set when a non-capture caller requested the current/in-flight reload so a one-shot CPU
    /// subtree capture keeps the reloaded pixels resident instead of releasing them afterward.
    keep_reloaded: bool,
}

/// Outcome of waiting for a `with_gpu_only(true)` reload during a synchronous CPU capture.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) enum ReloadWait {
    Ready(Arc<Decoded>),
    TimedOut,
    Unavailable,
}

/// Shared controller for a `with_gpu_only(true)` still image, held by both `State` and
/// `FrameData::GpuOnly`.
///
/// Lock order: `current` -> `extra_states` (dropped before locking any `FrameInner::frame`)
/// -> `FrameInner::frame`. No caller acquires `current` while holding `extra_states` or a frame
/// lock, so holding `current` across `Pixels` attach/restore/release keeps `current.decoded` and
/// `FrameData::GpuOnly::decoded` consistent for concurrent readers without lock-order cycles.
pub(crate) struct GpuOnlyImage {
    pub(crate) meta: GpuOnlyMeta,
    current: Mutex<GpuOnlyState>,
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    reload_done: std::sync::Condvar,
    reload: ReloadSpec,
    state: Weak<State>,
    extra_states: Mutex<Vec<Weak<State>>>,
}

impl GpuOnlyImage {
    pub(crate) fn new(decoded: Arc<Decoded>, reload: ReloadSpec, state: Weak<State>) -> Arc<Self> {
        rune_core::render_used::mark_image();
        crate::decode::register_decode_hooks();
        let meta = GpuOnlyMeta::from_decoded(&decoded);
        Arc::new(Self {
            meta,
            current: Mutex::new(GpuOnlyState {
                decoded: Some(decoded),
                reloading: false,
                keep_reloaded: false,
            }),
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            reload_done: std::sync::Condvar::new(),
            reload,
            state,
            extra_states: Mutex::new(Vec::new()),
        })
    }

    /// Registers `state` as a follower and seeds its initial `FrameData::GpuOnly` entry from
    /// `current.decoded` under `self.current`, releasing `extra_states` before locking
    /// `FrameInner::frame` (`current -> extra_states -> FrameInner::frame`) and dropping any
    /// displaced `FrameData` outside both locks.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn attach_follower_and_sync(self: &Arc<Self>, state: &Arc<State>) {
        let replaced = {
            let st = self.current.lock().unwrap_or_else(|e| e.into_inner());
            let weak = Arc::downgrade(state);
            {
                let mut extras = self.extra_states.lock().unwrap_or_else(|e| e.into_inner());
                extras.retain(|w| w.strong_count() > 0);
                if !extras.iter().any(|w| Weak::ptr_eq(w, &weak)) {
                    extras.push(weak);
                }
            }
            state.pixels.store_gpu_only_opt(Arc::clone(self), st.decoded.clone())
        };
        drop(replaced);
    }

    #[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png", feature = "gif"))]
    pub(crate) fn is_current_locked(&self) -> bool {
        matches!(self.current.try_lock(), Err(std::sync::TryLockError::WouldBlock))
    }

    #[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png", feature = "gif"))]
    pub(crate) fn try_extra_states_len(&self) -> Option<usize> {
        self.extra_states.try_lock().ok().map(|extras| extras.len())
    }

    /// Returns a snapshot of the currently resident CPU pixels, or `None` once released.
    pub(crate) fn snapshot(&self) -> Option<Arc<Decoded>> {
        self.current.lock().unwrap_or_else(|e| e.into_inner()).decoded.clone()
    }

    /// CPU bytes currently retained for this image (`0` once released after GPU upload).
    pub(crate) fn decoded_bytes(&self) -> usize {
        self.current
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .decoded
            .as_ref()
            .map_or(0, |d| d.decoded_bytes())
    }

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn is_wanted(&self) -> bool {
        if crate::decode::wanted(&self.state) {
            return true;
        }
        let mut extras = self.extra_states.lock().unwrap_or_else(|e| e.into_inner());
        extras.retain(|w| w.strong_count() > 0);
        !extras.is_empty()
    }

    /// Reads the maximum recency epoch across primary and follower states, pushing any upgraded
    /// `Arc<State>` into `retired` so callers drop strong references outside mutex locks.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn request_seq_keeping(&self, retired: &mut Vec<Arc<State>>) -> u64 {
        let mut seq = 0u64;
        if let Some(state) = self.state.upgrade() {
            seq = state.request_seq();
            retired.push(state);
        }
        let extras = self.extra_states.lock().unwrap_or_else(|e| e.into_inner());
        for extra in extras.iter().filter_map(Weak::upgrade) {
            seq = seq.max(extra.request_seq());
            retired.push(extra);
        }
        seq
    }

    fn live_states(&self) -> (Option<Arc<State>>, Vec<Arc<State>>) {
        let primary = self.state.upgrade();
        let extras = {
            let mut list = self.extra_states.lock().unwrap_or_else(|e| e.into_inner());
            list.retain(|w| w.strong_count() > 0);
            list.iter().filter_map(Weak::upgrade).collect()
        };
        (primary, extras)
    }

    /// Releases the CPU pixel buffer matching `uploaded` from both `Pixels` and `GpuOnlyImage`,
    /// keeping `meta` and `reload` intact and leaving any newer reload untouched.
    pub(crate) fn release_cpu(&self, uploaded: &Arc<Decoded>) {
        let (primary, extras, dropped) = {
            let mut st = self.current.lock().unwrap_or_else(|e| e.into_inner());
            let (primary, extras) = self.live_states();
            for state in primary.iter().chain(&extras) {
                state.pixels.release_gpu_only_decoded(uploaded);
            }
            let dropped = if st.decoded.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, uploaded)) {
                st.keep_reloaded = false;
                st.decoded.take()
            } else {
                None
            };
            (primary, extras, dropped)
        };
        drop(dropped);
        drop(extras);
        drop(primary);
    }

    /// Releases `uploaded` when it was reloaded solely for a one-shot CPU capture and no
    /// non-capture caller has since requested it to stay resident.
    pub(crate) fn release_capture_reload(&self, uploaded: &Arc<Decoded>) {
        let (primary, extras, dropped) = {
            let mut st = self.current.lock().unwrap_or_else(|e| e.into_inner());
            if st.keep_reloaded
                || st.reloading
                || !st.decoded.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, uploaded))
            {
                return;
            }
            let (primary, extras) = self.live_states();
            for state in primary.iter().chain(&extras) {
                state.pixels.release_gpu_only_decoded(uploaded);
            }
            (primary, extras, st.decoded.take())
        };
        drop(dropped);
        drop(extras);
        drop(primary);
    }

    /// Clears `reloading` when a reload cancels, fails, or could not be scheduled.
    pub(crate) fn clear_reloading(&self) {
        let mut st = self.current.lock().unwrap_or_else(|e| e.into_inner());
        st.reloading = false;
        st.keep_reloaded = false;
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        self.reload_done.notify_all();
    }

    /// Publishes re-decoded CPU pixels back into `GpuOnlyImage` and `Pixels`, waking subscribed
    /// windows without invalidating existing valid GPU slots in other atlases.
    pub(crate) fn finish_reload(self: &Arc<Self>, decoded: Arc<Decoded>) {
        let (primary, extras, replaced) = {
            let mut st = self.current.lock().unwrap_or_else(|e| e.into_inner());
            let (primary, extras) = self.live_states();
            if primary.is_none() && extras.is_empty() {
                st.reloading = false;
                st.keep_reloaded = false;
                #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
                self.reload_done.notify_all();
                return;
            }
            st.reloading = false;
            let replaced = st.decoded.replace(Arc::clone(&decoded));
            for state in primary.iter().chain(&extras) {
                state.pixels.restore_gpu_only_decoded(Arc::clone(self), Arc::clone(&decoded));
            }
            (primary, extras, replaced)
        };
        drop(replaced);
        for state in primary.into_iter().chain(extras) {
            state.pixels.notify_all();
            if let Some(target_device) = state.gpu.take_pending_reload_device() {
                let _queued = crate::gpu_upload::dispatch_gpu_upload(&state, target_device);
            } else if state.gpu.warm_requested() && !state.gpu.is_resident() {
                let _queued = crate::gpu_upload::dispatch_gpu_upload(&state, None);
            }
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        self.reload_done.notify_all();
    }

    /// Waits until `deadline` for an in-flight reload to populate CPU pixels.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn wait_for_reload(&self, deadline: rune_core::time::Instant) -> ReloadWait {
        let mut st = self.current.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(decoded) = &st.decoded {
                return ReloadWait::Ready(Arc::clone(decoded));
            }
            if !st.reloading {
                return ReloadWait::Unavailable;
            }
            let Some(remaining) = deadline.checked_duration_since(rune_core::time::now()) else {
                return ReloadWait::TimedOut;
            };
            if remaining.is_zero() {
                return ReloadWait::TimedOut;
            }
            let (next, res) = self
                .reload_done
                .wait_timeout(st, remaining)
                .unwrap_or_else(|e| e.into_inner());
            st = next;
            if res.timed_out() && st.decoded.is_none() && st.reloading {
                return ReloadWait::TimedOut;
            }
        }
    }

    /// Schedules an asynchronous re-decode from `reload` when CPU pixels are currently released
    /// and no reload is already in flight.
    pub(crate) fn request_reload(self: &Arc<Self>) {
        let _ = self.request_reload_inner(true);
    }

    /// Schedules a re-decode for a one-shot CPU capture, returning `true` when this call started
    /// a fresh reload (so the caller may release the temporary copy via
    /// [`Self::release_capture_reload`] once copied).
    pub(crate) fn request_reload_for_capture(self: &Arc<Self>) -> bool {
        self.request_reload_inner(false)
    }

    fn request_reload_inner(self: &Arc<Self>, keep: bool) -> bool {
        let Some(state) = self.state.upgrade() else {
            return false;
        };
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        state.touch_request_seq();
        drop(state);
        {
            let mut st = self.current.lock().unwrap_or_else(|e| e.into_inner());
            if st.decoded.is_some() || st.reloading {
                if keep {
                    st.keep_reloaded = true;
                }
                return false;
            }
            st.reloading = true;
            st.keep_reloaded = keep;
        }
        let input = self.reload.input.clone().into_input();
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            if !crate::decode::decode_later(crate::decode::Job {
                target: crate::decode::JobTarget::Reload(Arc::clone(self)),
                input,
                svg_fonts: self.reload.svg_fonts.clone(),
                waker: self.reload.waker.clone(),
                ktx2_register: None,
            }) {
                self.clear_reloading();
                return false;
            }
            true
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        {
            if !crate::decode::reload_gpu_only_later(Arc::clone(self), input) {
                self.clear_reloading();
                return false;
            }
            true
        }
    }
}

/// Runs a `wasm32` `with_gpu_only(true)` reload when invoked via `decode::DECODE_HOOKS` so
/// `request_reload` never statically roots `decode_input_web` or `Input::decode`.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) fn run_reload_wasm(handle: Arc<GpuOnlyImage>, input: Input) {
    #[cfg(feature = "web-browser")]
    {
        rune_core::web_promise::spawn_local(async move {
            let guard = ReloadGuard::new(Arc::clone(&handle));
            let weak = handle.state.clone();
            let alive = || crate::decode::wanted(&weak);
            if !alive() {
                return;
            }
            let svg_fonts = handle.reload.svg_fonts.clone();
            let decoded = crate::cache::decode_input_web(input, svg_fonts, &weak, &alive).await;
            if let Some(Ok(decoded)) = decoded
                && decoded.motion.is_none()
                && decoded.is_non_empty()
            {
                let wake = handle.reload.waker.clone();
                guard.finish(Arc::new(decoded));
                wake();
            }
        });
    }
    #[cfg(not(feature = "web-browser"))]
    {
        let guard = ReloadGuard::new(Arc::clone(&handle));
        let weak = handle.state.clone();
        let alive = || crate::decode::wanted(&weak);
        if !alive() {
            return;
        }
        if let Some(Ok(decoded)) = input.decode(&handle.reload.svg_fonts, &alive)
            && decoded.motion.is_none()
            && decoded.is_non_empty()
        {
            let wake = handle.reload.waker.clone();
            guard.finish(Arc::new(decoded));
            wake();
        }
    }
}

/// Ensures `reloading` resets to `false` if a reload job cancels, errors, or unwinds before
/// calling [`Self::finish`].
pub(crate) struct ReloadGuard(Option<Arc<GpuOnlyImage>>);

impl ReloadGuard {
    pub(crate) fn new(handle: Arc<GpuOnlyImage>) -> Self {
        Self(Some(handle))
    }

    pub(crate) fn finish(mut self, decoded: Arc<Decoded>) {
        if let Some(handle) = self.0.take() {
            handle.finish_reload(decoded);
        }
    }
}

impl Drop for ReloadGuard {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.clear_reloading();
        }
    }
}