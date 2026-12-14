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
        max_px: Option<u32>,
        limits: ImageLimits,
    },
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    File {
        path: std::path::PathBuf,
        px: u32,
        scaled: bool,
        limits: ImageLimits,
    },
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    Url {
        url: String,
        px: u32,
        scaled: bool,
        limits: ImageLimits,
    },
}

impl ReloadInput {
    /// Captures a lightweight re-decode source before `input` moves into the initial decode job.
    pub(crate) fn from_input(input: &Input) -> Option<Self> {
        let default_limits = ImageLimits::new();
        match input {
            Input::Encoded(bytes) if default_limits.gpu_only() => Some(Self::Encoded {
                bytes: Arc::clone(bytes),
                max_px: None,
                limits: default_limits,
            }),
            Input::EncodedLimited(bytes, limits) if limits.gpu_only() => Some(Self::Encoded {
                bytes: Arc::clone(bytes),
                max_px: None,
                limits: **limits,
            }),
            Input::EncodedScaled(bytes, max_px) if default_limits.gpu_only() => {
                Some(Self::Encoded {
                    bytes: Arc::clone(bytes),
                    max_px: Some(*max_px),
                    limits: default_limits,
                })
            }
            Input::EncodedScaledLimited(bytes, max_px, limits) if limits.gpu_only() => {
                Some(Self::Encoded {
                    bytes: Arc::clone(bytes),
                    max_px: Some(*max_px),
                    limits: **limits,
                })
            }
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            Input::File(path, px) if default_limits.gpu_only() => Some(Self::File {
                path: path.clone(),
                px: *px,
                scaled: false,
                limits: default_limits,
            }),
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            Input::FileLimited(limited) if limited.2.gpu_only() => Some(Self::File {
                path: limited.0.clone(),
                px: limited.1,
                scaled: false,
                limits: limited.2,
            }),
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            Input::FileScaled(scaled) if scaled.2.gpu_only() => Some(Self::File {
                path: scaled.0.clone(),
                px: scaled.1,
                scaled: true,
                limits: scaled.2,
            }),
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            Input::Url(url, px) if default_limits.gpu_only() => Some(Self::Url {
                url: url.clone(),
                px: *px,
                scaled: false,
                limits: default_limits,
            }),
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            Input::UrlLimited(limited) if limited.2.gpu_only() => Some(Self::Url {
                url: limited.0.clone(),
                px: limited.1,
                scaled: false,
                limits: limited.2,
            }),
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            Input::UrlScaled(scaled) if scaled.2.gpu_only() => Some(Self::Url {
                url: scaled.0.clone(),
                px: scaled.1,
                scaled: true,
                limits: scaled.2,
            }),
            _ => None,
        }
    }

    pub(crate) fn into_input(self) -> Input {
        match self {
            Self::Encoded { bytes, max_px: None, limits } => {
                Input::EncodedLimited(bytes, Box::new(limits))
            }
            Self::Encoded { bytes, max_px: Some(max_px), limits } => {
                Input::EncodedScaledLimited(bytes, max_px, Box::new(limits))
            }
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            Self::File { path, px, scaled: false, limits } => {
                Input::FileLimited(Box::new((path, px, limits)))
            }
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            Self::File { path, px, scaled: true, limits } => {
                Input::FileScaled(Box::new((path, px, limits)))
            }
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            Self::Url { url, px, scaled: false, limits } => {
                Input::UrlLimited(Box::new((url, px, limits)))
            }
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            Self::Url { url, px, scaled: true, limits } => {
                Input::UrlScaled(Box::new((url, px, limits)))
            }
        }
    }
}

pub(crate) struct ReloadSpec {
    pub(crate) input: ReloadInput,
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
}

/// Shared controller for a `with_gpu_only(true)` still image, held by both `State` and
/// `FrameData::GpuOnly`.
pub(crate) struct GpuOnlyImage {
    pub(crate) meta: GpuOnlyMeta,
    current: Mutex<GpuOnlyState>,
    #[cfg(test)]
    test_initial: std::sync::OnceLock<Arc<Decoded>>,
    reload: ReloadSpec,
    state: Weak<State>,
    extra_states: Mutex<Vec<Weak<State>>>,
}

impl GpuOnlyImage {
    pub(crate) fn new(decoded: Arc<Decoded>, reload: ReloadSpec, state: Weak<State>) -> Arc<Self> {
        let meta = GpuOnlyMeta::from_decoded(&decoded);
        #[cfg(test)]
        let test_initial = {
            let cell = std::sync::OnceLock::new();
            let _ = cell.set(Arc::clone(&decoded));
            cell
        };
        Arc::new(Self {
            meta,
            current: Mutex::new(GpuOnlyState { decoded: Some(decoded), reloading: false }),
            #[cfg(test)]
            test_initial,
            reload,
            state,
            extra_states: Mutex::new(Vec::new()),
        })
    }

    /// Test-only accessor borrowing the initial decoded pixels before release.
    #[cfg(test)]
    pub(crate) fn decoded_for_test(&self) -> Option<&Decoded> {
        self.test_initial.get().map(Arc::as_ref)
    }

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(crate) fn attach_follower_state(&self, state: Weak<State>) {
        let mut extras = self.extra_states.lock().unwrap_or_else(|e| e.into_inner());
        extras.retain(|w| w.strong_count() > 0);
        if !extras.iter().any(|w| Weak::ptr_eq(w, &state)) {
            extras.push(state);
        }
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

    /// Releases the CPU pixel buffer matching `uploaded` from both `Pixels` and `GpuOnlyImage`,
    /// keeping `meta` and `reload` intact and leaving any newer reload untouched.
    pub(crate) fn release_cpu(&self, uploaded: &Arc<Decoded>) {
        if let Some(state) = self.state.upgrade() {
            state.pixels.release_gpu_only_decoded(uploaded);
        }
        let extras: Vec<Arc<State>> = {
            let mut list = self.extra_states.lock().unwrap_or_else(|e| e.into_inner());
            list.retain(|w| w.strong_count() > 0);
            list.iter().filter_map(Weak::upgrade).collect()
        };
        for extra in extras {
            extra.pixels.release_gpu_only_decoded(uploaded);
        }
        let dropped = {
            let mut st = self.current.lock().unwrap_or_else(|e| e.into_inner());
            if st.decoded.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, uploaded)) {
                st.decoded.take()
            } else {
                None
            }
        };
        drop(dropped);
    }

    /// Clears `reloading` when a reload cancels, fails, or could not be scheduled.
    pub(crate) fn clear_reloading(&self) {
        let mut st = self.current.lock().unwrap_or_else(|e| e.into_inner());
        st.reloading = false;
    }

    /// Publishes re-decoded CPU pixels back into `GpuOnlyImage` and `Pixels`, waking subscribed
    /// windows without invalidating existing valid GPU slots in other atlases.
    pub(crate) fn finish_reload(self: &Arc<Self>, decoded: Arc<Decoded>) {
        let primary = self.state.upgrade();
        let extras: Vec<Arc<State>> = {
            let mut list = self.extra_states.lock().unwrap_or_else(|e| e.into_inner());
            list.retain(|w| w.strong_count() > 0);
            list.iter().filter_map(Weak::upgrade).collect()
        };
        if primary.is_none() && extras.is_empty() {
            self.clear_reloading();
            return;
        }
        let replaced = {
            let mut st = self.current.lock().unwrap_or_else(|e| e.into_inner());
            st.reloading = false;
            st.decoded.replace(Arc::clone(&decoded))
        };
        drop(replaced);
        for state in primary.into_iter().chain(extras) {
            state.pixels.restore_gpu_only(Arc::clone(self), Arc::clone(&decoded));
            state.pixels.notify_all();
            if let Some(target_device) = state.gpu.take_pending_reload_device() {
                let _queued = crate::gpu_upload::dispatch_gpu_upload(&state, target_device);
            } else if state.gpu.warm_requested() && !state.gpu.is_resident() {
                let _queued = crate::gpu_upload::dispatch_gpu_upload(&state, None);
            }
        }
    }

    /// Schedules an asynchronous re-decode from `reload` when CPU pixels are currently released
    /// and no reload is already in flight.
    pub(crate) fn request_reload(self: &Arc<Self>) {
        if self.state.strong_count() == 0 {
            return;
        }
        {
            let mut st = self.current.lock().unwrap_or_else(|e| e.into_inner());
            if st.decoded.is_some() || st.reloading {
                return;
            }
            st.reloading = true;
        }
        let input = self.reload.input.clone().into_input();
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            if !crate::decode::decode_later(crate::decode::Job {
                target: crate::decode::JobTarget::Reload(Arc::clone(self)),
                input,
                waker: self.reload.waker.clone(),
                ktx2_register: None,
            }) {
                self.clear_reloading();
            }
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        {
            let handle = Arc::clone(self);
            wasm_bindgen_futures::spawn_local(async move {
                let guard = ReloadGuard::new(Arc::clone(&handle));
                let weak = handle.state.clone();
                let alive = || crate::decode::wanted(&weak);
                if !alive() {
                    return;
                }
                let decoded = crate::cache::decode_input_web(input, &weak, &alive).await;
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