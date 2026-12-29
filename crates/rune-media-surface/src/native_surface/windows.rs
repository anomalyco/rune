//! D3D shared textures from another process or API, read on Rune's D3D12 device.
//!
//! Producers deliver `BGRA8`, `RGBA16F`, `NV12`, or `P010` frames via:
//! - a named shared texture ([`SharedTexture::named`]),
//! - an unnamed NT shared handle ([`SharedTexture::from_nt_handle`]),
//! - a shared `ID3D11Texture2D` ([`SharedTexture::from_d3d11_texture`]) or `ID3D12Resource`
//!   ([`SharedTexture::from_d3d12_resource`]), including indexed slices of texture arrays, or
//! - a non-shared D3D11 decoder texture array copied on the GPU through [`D3d11FrameBridge`],
//!   on the adapter from [`adapter_luid`] (or observe it without polling via
//!   [`on_adapter_luid`] / [`wait_adapter_luid`]; callbacks run outside `GPU_INIT` and
//!   internal locks, and may execute concurrently or out of order with a late subscriber's
//!   initial delivery — read [`adapter_luid`] for the latest value).
//!
//! Rune copies a pushed frame into a pooled texture of its own the first time it draws it, so the
//! shared texture is read once, in one short submission. When the frame names a release fence or
//! attaches [`SharedTexture::on_release`], Rune signals/fires it after that copy completes on the
//! GPU; the producer may write the texture again once released.

#![allow(unsafe_code)]

mod acquire;
mod cache;
mod copy;
mod d3d11;
mod device;
pub(crate) mod format;
mod shared;

pub use rune_gpu::win_com::{
    ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, ID3D12Resource,
};
pub use d3d11::D3d11FrameBridge;
pub use device::{adapter_luid, on_adapter_luid, wait_adapter_luid};
#[doc(hidden)]
pub use device::{
    DecodedPlanes, VideoFences, device_generation, presenting_device, wait_presenting_device,
};
pub(crate) use device::{PendingAdapterNotify, note_adapter, release_decoded, release_removed_device};
pub use shared::SharedTexture;

use super::*;
#[cfg(test)]
#[cfg(test)]
use rune_win32::Win32::Foundation::{CloseHandle, GENERIC_ALL, HANDLE};
#[cfg(test)]
use rune_gpu::win_com::{D3D12_RESOURCE_DIMENSION_TEXTURE2D, wide_nul};
use rune_gpu::win_com::{DxWrapper, ID3D12Fence};
use cache::{CachedFence, CachedTexture, RetainedFence, retire_fences_on};
#[cfg(test)]
use cache::{STALE_IMPORTS, TextureKey};
use std::collections::VecDeque;
use std::sync::Weak;


/// Owned copy targets kept per active surface: enough to avoid stalling against in-flight
/// swapchain frames while capping VRAM well below `KEPT_BINDS`.
const COPY_SLOTS: usize = 3;

struct PendingSignal {
    surface: usize,
    name: String,
    fence: ID3D12Fence,
    value: u64,
}

pub(crate) struct Importer {
    device: rune_gpu::Device,
    /// Queue used for shared copies and raw `ID3D12CommandQueue::Signal` calls, kept so
    /// evicted or dropped signaled fences can be retired behind a wgpu submission.
    queue: Option<rune_gpu::Queue>,
    textures: VecDeque<CachedTexture>,
    fences: VecDeque<CachedFence>,
    /// Per-surface monotonic import counter (keyed by `NativeSurface::key()`).
    import_counts: Vec<(usize, u64)>,
    /// Per-surface ring of owned copy targets, sized lazily up to `COPY_SLOTS`.
    copies: Vec<copy::CopyRing>,
    /// Decoded pictures' plane wrappers, by resource: a decoder cycles a few textures. Each goes
    /// once its decoder and every picture in it are gone.
    planes: Vec<(usize, Weak<DecodedPlanes>, [rune_gpu::Texture; 2])>,
    /// Shared-texture copy commands batched across one `prepare()` call, submitted together in
    /// `flush_batch` so multiple shared surfaces share one `CommandEncoder` and one `queue.submit`.
    pending_copy: Option<rune_gpu::CommandEncoder>,
    /// Signaled fences evicted since the last submission; attached to `pending_copy` when one is
    /// submitted so fence retirement does not force an extra empty `queue.submit`.
    pending_retire: Vec<RetainedFence>,
    /// One-shot producer release callbacks for copies recorded in `pending_copy`, retired from
    /// `on_submitted_work_done` strictly after the copy submission completes.
    pending_releases: Vec<Arc<release::ReleaseGuard>>,
    /// Internal ring-slot leases (e.g. `D3d11FrameBridge`) held until `pending_copy` completes.
    pending_leases: Vec<Arc<()>>,
    /// Acquire waits and release-fence signals bracketing `pending_copy`'s submission.
    pending_waits: Vec<acquire::PendingWait>,
    pending_signals: Vec<PendingSignal>,
    /// Set when a retirement submission or resize drop happened during `import` so the caller
    /// wakes `CompletionWorker` at the end of `prepare`.
    needs_poll: bool,
    #[cfg(test)]
    in_flight_fences: Arc<std::sync::atomic::AtomicUsize>,
    #[cfg(test)]
    submits: usize,
    #[cfg(test)]
    source_wraps: usize,
}

impl Drop for Importer {
    fn drop(&mut self) {
        self.pending_copy = None;
        self.pending_waits.clear();
        self.pending_signals.clear();
        self.pending_releases.clear();
        self.pending_leases.clear();
        let mut retired = std::mem::take(&mut self.pending_retire);
        let fences = std::mem::take(&mut self.fences);
        retired.extend(
            fences
                .into_iter()
                .filter(|e| e.signaled)
                .map(|e| self.wrap_retained(e.fence)),
        );
        retire_fences_on(&self.device, self.queue.as_ref(), retired);
    }
}

impl Importer {
    pub fn new(device: &rune_gpu::Device) -> Result<Self, String> {
        if device.try_raw_d3d12_device().is_none() {
            return Err("shared textures need Rune's D3D12 backend".into());
        }
        Ok(Self {
            device: device.clone(),
            queue: None,
            textures: VecDeque::new(),
            fences: VecDeque::new(),
            import_counts: Vec::new(),
            copies: Vec::new(),
            planes: Vec::new(),
            pending_copy: None,
            pending_retire: Vec::new(),
            pending_releases: Vec::new(),
            pending_leases: Vec::new(),
            pending_waits: Vec::new(),
            pending_signals: Vec::new(),
            needs_poll: false,
            #[cfg(test)]
            in_flight_fences: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            #[cfg(test)]
            submits: 0,
            #[cfg(test)]
            source_wraps: 0,
        })
    }

    /// The two planes of a decoded picture as R8 and RG8 textures over its own resource, once the
    /// decoder's write of `value` is done on the GPU. The wrappers start and stay in the combined
    /// shader resource state (`NON_PIXEL_SHADER_RESOURCE | PIXEL_SHADER_RESOURCE`, matching DX12
    /// bind-group tracking): a shared resource leaves every submission in COMMON and is promoted to
    /// a read state implicitly, so Rune never emits an explicit transition barrier on it.
    pub fn import_decoded(
        &mut self,
        queue: &rune_gpu::Queue,
        planes: &Arc<DecodedPlanes>,
        value: u64,
    ) -> Result<[rune_gpu::Texture; 2], String> {
        let raw_dev = self
            .device
            .try_raw_d3d12_device()
            .ok_or("decoded video needs Rune's D3D12 backend")?;
        if raw_dev.as_raw() as usize != planes.device {
            return Err("the video was decoded for another GPU device".into());
        }
        let key = planes.resource.as_raw() as usize;
        let textures = match self
            .planes
            .iter()
            .find(|(k, live, _)| *k == key && live.strong_count() > 0)
        {
            Some((_, _, textures)) => textures.clone(),
            None => {
                let [w, h] = planes.size;
                let initial_state =
                    rune_gpu::win_com::D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
                        | rune_gpu::win_com::D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
                let wrap = |format, width, height, plane| {
                    let desc = pipeline::descriptor(width, height, format);
                    self.device.texture_from_d3d12_plane(
                        planes.resource.clone(),
                        &desc,
                        initial_state,
                        plane,
                    )
                };
                let textures = [
                    wrap(rune_gpu::TextureFormat::R8Unorm, w, h, 0),
                    wrap(rune_gpu::TextureFormat::Rg8Unorm, w / 2, h / 2, 1),
                ];
                self.forget_gone_planes();
                self.planes
                    .push((key, Arc::downgrade(planes), textures.clone()));
                textures
            }
        };
        queue
            .wait_d3d12_fence(&planes.fences.ready, value)
            .map_err(|e| format!("wait for the decoder: {e}"))?;
        Ok(textures)
    }

    /// Copies `frame` into a pooled texture of Rune's own, submits immediately, and signals its
    /// release fence (or defers when an unsignaled fence uses `FenceWaitMode::DeferUntilSignaled`).
    pub fn import(
        &mut self,
        queue: &rune_gpu::Queue,
        surface: usize,
        frame: &SharedTexture,
    ) -> Result<fence::ImportStep<([rune_gpu::Texture; 2], Option<Arc<()>>)>, String> {
        let copied = self.import_batched(queue, surface, frame, 0);
        let errors = self.flush_batch(Some(queue));
        if let Some((_, err)) = errors.into_iter().find(|(s, _)| *s == surface) {
            return Err(err);
        }
        copied
    }

    /// Encodes `frame`'s copy into the shared batch encoder and defers acquire wait, submission,
    /// and release fence signaling until `finish_batch` / `flush_batch`.
    pub(crate) fn import_batched(
        &mut self,
        queue: &rune_gpu::Queue,
        surface: usize,
        frame: &SharedTexture,
        frame_gen: u64,
    ) -> Result<fence::ImportStep<([rune_gpu::Texture; 2], Option<Arc<()>>)>, String> {
        self.queue = Some(queue.clone());
        let wait = self.prepare_acquire(surface, frame.acquire())?;
        let wait = match wait {
            fence::ImportStep::Deferred(step) => return Ok(fence::ImportStep::Deferred(step)),
            fence::ImportStep::Ready(w) => w,
        };
        let import_gen = self.next_import_gen(surface);
        let release = frame.take_release();
        let slot_lease = frame.take_slot_lease();
        let fence = match frame.release_info() {
            Some((name, value)) => Some((
                self.fence(surface, name, acquire::FenceRole::Release)?,
                name.to_owned(),
                value,
            )),
            None => {
                let retired = self.take_surface_fences(surface, acquire::FenceRole::Release, None);
                self.pending_retire.extend(retired);
                None
            }
        };
        let copied = self.encode_copy(surface, import_gen, frame_gen, frame);
        if copied.is_ok() {
            if let Some(guard) = release {
                self.pending_releases.push(guard);
            }
            if let Some(lease) = slot_lease {
                self.pending_leases.push(lease);
            }
            if let Some(w) = wait {
                if w.name.is_none() {
                    self.pending_retire
                        .push(self.wrap_retained(w.fence.clone()));
                }
                self.pending_waits.push(w);
            }
        }
        if let Some((fence, name, value)) = fence {
            self.pending_signals.push(PendingSignal {
                surface,
                name,
                fence,
                value,
            });
        }
        copied.map(fence::ImportStep::Ready)
    }

    fn prepare_acquire(
        &mut self,
        surface: usize,
        acq: Option<&fence::WinFence>,
    ) -> Result<fence::ImportStep<Option<acquire::PendingWait>>, String> {
        let Some(acq) = acq else {
            let retired = self.take_surface_fences(surface, acquire::FenceRole::Acquire, None);
            self.pending_retire.extend(retired);
            return Ok(fence::ImportStep::Ready(None));
        };
        let (d3d, name) = match &acq.kind {
            fence::WinFenceKind::Named(name) if name.is_empty() => {
                return Err("D3D12 shared fence name must not be empty".into());
            }
            fence::WinFenceKind::Named(name) => (
                self.fence(surface, name, acquire::FenceRole::Acquire)?,
                Some(name.clone()),
            ),
            fence::WinFenceKind::Handle(h) => {
                let retired = self.take_surface_fences(surface, acquire::FenceRole::Acquire, None);
                self.pending_retire.extend(retired);
                (acquire::open_handle_fence(&self.device, h)?, None)
            }
        };
        let done = acquire::is_fence_completed(&d3d, acq.value)?;
        match fence::resolve_wait_strategy(true, done, acq.mode, true) {
            fence::WaitStrategy::ReadyNow => Ok(fence::ImportStep::Ready(None)),
            fence::WaitStrategy::DeferOffThread => Ok(fence::ImportStep::Deferred(
                acquire::make_wait_step(d3d, acq.value),
            )),
            fence::WaitStrategy::GpuWait => {
                Ok(fence::ImportStep::Ready(Some(acquire::PendingWait {
                    surface,
                    name,
                    fence: d3d,
                    value: acq.value,
                })))
            }
        }
    }

    /// Lets go of decoded plane wrappers whose decoder and pictures are gone, and prunes cached
    /// shared handles, fences, and copy rings for surfaces no longer live. Returns true when any
    /// texture, copy ring, or fence retirement needs `CompletionWorker` polling.
    pub fn forget_gone(&mut self, is_live_shared: impl FnMut(usize) -> bool) -> bool {
        let (wake, _) = self.finish_batch(None, is_live_shared);
        wake
    }

    /// Returns and clears whether a submitted copy or fence retirement needs completion polling.
    pub(crate) fn take_needs_poll(&mut self) -> bool {
        std::mem::take(&mut self.needs_poll)
    }

    /// Prunes gone surfaces, submits any batched shared-texture copies together with retired
    /// fences in a single `queue.submit`, then issues deferred release-fence signals strictly
    /// after that submission.
    pub(crate) fn finish_batch(
        &mut self,
        queue: Option<&rune_gpu::Queue>,
        is_live_shared: impl FnMut(usize) -> bool,
    ) -> (bool, Vec<(usize, String)>) {
        let dropped = self.forget_gone_defer(is_live_shared);
        let errors = self.flush_batch(queue);
        (std::mem::take(&mut self.needs_poll) || dropped, errors)
    }

    fn forget_gone_defer(&mut self, mut is_live_shared: impl FnMut(usize) -> bool) -> bool {
        let before = self.planes.len() + self.textures.len() + self.copies.len();
        self.forget_gone_planes();
        // Dropping cached `ID3D12Resource` clones here is GPU-safe: every submitted copy already
        // moved its own COM reference into a `rune_gpu::Texture` retained by wgpu until completion.
        self.textures
            .retain(|e| e.is_live() && is_live_shared(e.surface));
        self.copies.retain(|c| is_live_shared(c.surface));
        self.import_counts
            .retain(|(surface, _)| is_live_shared(*surface));
        let mut i = 0;
        while i < self.fences.len() {
            if is_live_shared(self.fences[i].surface) {
                i += 1;
            } else if let Some(evicted) = self.fences.remove(i)
                && evicted.signaled
            {
                self.pending_retire.push(self.wrap_retained(evicted.fence));
            }
        }
        self.planes.len() + self.textures.len() + self.copies.len() < before
    }

    fn flush_batch(&mut self, queue: Option<&rune_gpu::Queue>) -> Vec<(usize, String)> {
        let queue = queue.cloned().or_else(|| self.queue.clone());
        let encoder = self.pending_copy.take();
        let waits = std::mem::take(&mut self.pending_waits);
        let mut retired = std::mem::take(&mut self.pending_retire);
        let releases = std::mem::take(&mut self.pending_releases);
        let leases = std::mem::take(&mut self.pending_leases);
        let signals = std::mem::take(&mut self.pending_signals);
        let mut errors = Vec::new();
        let mut submitted_retire = false;
        if let Some(encoder) = encoder {
            let (waited_named, wait_errs) = acquire::issue_queue_waits(queue.as_ref(), waits);
            errors.extend(wait_errs);
            for (s, n, f) in waited_named {
                self.mark_fence_signaled(s, acquire::FenceRole::Acquire, &n, f, &mut retired);
            }
            if !retired.is_empty() || !releases.is_empty() || !leases.is_empty() {
                encoder.on_submitted_work_done(move || {
                    drop(retired);
                    drop(releases);
                    drop(leases);
                });
                submitted_retire = true;
            }
            if let Some(queue) = queue.as_ref() {
                queue.submit([encoder.finish()]);
                #[cfg(test)]
                {
                    self.submits += 1;
                }
            }
        } else {
            drop((waits, releases, leases));
            if !retired.is_empty() {
                submitted_retire = retire_fences_on(&self.device, queue.as_ref(), retired);
                #[cfg(test)]
                if submitted_retire {
                    self.submits += 1;
                }
            }
        }
        if submitted_retire {
            self.needs_poll = true;
        }
        let mut post_signal_retire = Vec::new();
        if !signals.is_empty() {
            for sig in signals {
                let Some(q) = queue.as_ref() else {
                    errors.push((
                        sig.surface,
                        "shared textures need Rune's D3D12 backend".into(),
                    ));
                    continue;
                };
                if let Err(e) = q.signal_d3d12_fence(&sig.fence, sig.value) {
                    errors.push((sig.surface, format!("signal release fence: {e}")));
                    continue;
                }
                // If the surface was evicted (e.g. copy failed) after opening this fence, retire
                // the signaled fence strictly after this Signal.
                self.mark_fence_signaled(
                    sig.surface,
                    acquire::FenceRole::Release,
                    &sig.name,
                    sig.fence,
                    &mut post_signal_retire,
                );
            }
        }
        if !post_signal_retire.is_empty()
            && retire_fences_on(&self.device, queue.as_ref(), post_signal_retire)
        {
            self.needs_poll = true;
            #[cfg(test)]
            {
                self.submits += 1;
            }
        }
        errors
    }

    fn forget_gone_planes(&mut self) {
        self.planes.retain(|(_, live, _)| live.strong_count() > 0);
    }

    fn next_import_gen(&mut self, surface: usize) -> u64 {
        if let Some((_, count)) = self.import_counts.iter_mut().find(|(s, _)| *s == surface) {
            *count += 1;
            *count
        } else {
            self.import_counts.push((surface, 1));
            1
        }
    }

    fn encode_copy(
        &mut self,
        surface: usize,
        import_gen: u64,
        frame_gen: u64,
        frame: &SharedTexture,
    ) -> Result<([rune_gpu::Texture; 2], Option<Arc<()>>), String> {
        let fmt = frame.format();
        if matches!(fmt, Format::P010Video | Format::P010Full)
            && !pipeline::supports_16bit_unorm(&self.device)
        {
            return Err(
                "10-bit P010 import requires rune_gpu::Features::TEXTURE_FORMAT_16BIT_NORM on wgpu devices"
                    .into(),
            );
        }
        if matches!(fmt, Format::AyuvVideo | Format::AyuvFull)
            && !self.device.features().contains(rune_gpu::Features::TEXTURE_FORMAT_AYUV)
        {
            return Err(
                "8-bit AYUV import requires rune_gpu::Features::TEXTURE_FORMAT_AYUV on this DX12 device"
                    .into(),
            );
        }
        if matches!(fmt, Format::Y410Video | Format::Y410Full)
            && !self.device.features().contains(rune_gpu::Features::TEXTURE_FORMAT_Y410)
        {
            return Err(
                "10-bit Y410 import requires rune_gpu::Features::TEXTURE_FORMAT_Y410 on this DX12 device"
                    .into(),
            );
        }
        let (source_textures, array_size) = self.texture(surface, import_gen, frame)?;
        let (owned, lease) = copy::acquire_copy_slot(
            &self.device,
            &mut self.copies,
            &mut self.needs_poll,
            surface,
            frame.size(),
            fmt,
            frame_gen,
        );
        let encoder = self.pending_copy.get_or_insert_with(|| {
            self.device
                .create_command_encoder(&rune_gpu::CommandEncoderDescriptor {
                    label: Some("shared texture copy"),
                })
        });
        copy::encode_resource_copy(
            encoder,
            &source_textures,
            frame.size(),
            array_size,
            frame.array_slice_index(),
            &owned,
        );
        Ok((owned, lease))
    }
}

impl Importer {
    /// Shrinks every surface's idle `CopyRing` from `COPY_SLOTS` down to 1 resident slot while
    /// preserving any actively leased (`in_use > 0`) slots.
    #[allow(dead_code)]
    pub(crate) fn trim_idle_copies(&mut self) -> bool {
        let mut evicted = Vec::new();
        self.trim_idle_copies_with(u64::MAX, |_| false, &mut evicted)
    }

    /// Shrinks idle (`current_frame_gen > last_import_frame_gen`) or unshown (`!is_shown`)
    /// surfaces' `CopyRing`s from `COPY_SLOTS` down to 1 resident slot.
    pub(crate) fn trim_idle_copies_with(
        &mut self,
        current_frame_gen: u64,
        is_shown: impl Fn(usize) -> bool,
        evicted_out: &mut Vec<rune_gpu::Texture>,
    ) -> bool {
        let dropped =
            copy::trim_idle_copy_rings(&mut self.copies, current_frame_gen, is_shown, evicted_out);
        self.needs_poll |= dropped;
        dropped
    }

    /// Logical bytes and distinct plane count of unleased copy-ring slots (`in_use == 0`).
    pub(super) fn idle_pool_residency(&self) -> (u64, u32) {
        self.copies
            .iter()
            .flat_map(|r| &r.slots)
            .filter(|s| s.in_use.strong_count() == 0)
            .fold((0u64, 0u32), |(b, n), s| {
                let (sb, sn) = pipeline::copy_slot_bytes(&s.textures);
                (b.saturating_add(sb), n.saturating_add(sn))
            })
    }
}

#[cfg(test)]
impl Importer {
    pub(super) fn cached_texture_names(&self) -> Vec<&str> {
        self.textures
            .iter()
            .filter_map(|e| match &e.key {
                TextureKey::Named(name) => Some(name.as_str()),
                TextureKey::NtHandle(_) => None,
            })
            .collect()
    }

    pub(super) fn cached_texture_count(&self) -> usize {
        self.textures.len()
    }

    pub(super) fn cached_fence_count(&self) -> usize {
        self.fences.len()
    }

    pub(super) fn in_flight_fences_counter(&self) -> Arc<std::sync::atomic::AtomicUsize> {
        self.in_flight_fences.clone()
    }

    pub(super) fn copy_pool_counts(&self) -> Vec<(usize, [u32; 2], usize)> {
        self.copies
            .iter()
            .map(|c| (c.surface, c.size, c.slots.len()))
            .collect()
    }

    pub(super) fn submit_count(&self) -> usize {
        self.submits
    }

    pub(super) fn source_wrap_count(&self) -> usize {
        self.source_wraps
    }

    pub(super) fn cached_decoded_planes(
        &self,
        planes: &DecodedPlanes,
    ) -> Option<&[rune_gpu::Texture; 2]> {
        let key = planes.resource.as_raw() as usize;
        self.planes
            .iter()
            .find(|(k, live, _)| *k == key && live.strong_count() > 0)
            .map(|(_, _, textures)| textures)
    }
}

#[cfg(test)]
#[path = "windows_tests.rs"]
mod tests;
#[cfg(test)]
mod yuv_tests;
