//! D3D shared textures from another process or API, read on Rune's D3D12 device.
//!
//! Producers deliver `BGRA8`, `RGBA16F`, `NV12`, or `P010` frames via:
//! - a named shared texture ([`SharedTexture::named`]),
//! - an unnamed NT shared handle ([`SharedTexture::from_nt_handle`]),
//! - a shared `ID3D11Texture2D` ([`SharedTexture::from_d3d11_texture`]) or `ID3D12Resource`
//!   ([`SharedTexture::from_d3d12_resource`]), including indexed slices of texture arrays, or
//! - a non-shared D3D11 decoder texture array copied on the GPU through [`D3d11FrameBridge`],
//! on the adapter from [`adapter_luid`].
//!
//! Rune copies a pushed frame into a pooled texture of its own the first time it draws it, so the
//! shared texture is read once, in one short submission. When the frame names a release fence or
//! attaches [`SharedTexture::on_release`], Rune signals/fires it after that copy completes on the
//! GPU; the producer may write the texture again once released.

#![allow(unsafe_code)]

mod acquire;
mod copy;
mod d3d11;
mod device;
pub(crate) mod format;
mod shared;

pub use d3d11::D3d11FrameBridge;
pub use device::adapter_luid;
pub(crate) use device::{
    DecodedPlanes, VideoFences, device_generation, note_adapter, presenting_device,
    release_decoded, release_removed_device,
};
pub use shared::SharedTexture;
pub use ::windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
pub use ::windows::Win32::Graphics::Direct3D12::ID3D12Resource;

use super::*;
use ::windows::Win32::Foundation::{CloseHandle, GENERIC_ALL, HANDLE};
use ::windows::Win32::Graphics::Direct3D12::{
    D3D12_RESOURCE_DIMENSION_TEXTURE2D, ID3D12Device, ID3D12Fence,
};
use ::windows::core::{HSTRING, Interface};
use shared::SharedSource;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::sync::Weak;
#[cfg(test)]
use std::sync::atomic::Ordering;
use wgpu::hal::api::Dx12;

/// How many opened textures and fences an importer keeps across active surfaces.
const OPENED: usize = 16;
/// Imports on one surface without touching a cached shared texture before it is considered
/// abandoned (e.g. a producer recreated handles at the same dimensions). Matches `OPENED` so
/// producers cycling up to 16 ring textures stay cached without reopening every frame.
const STALE_IMPORTS: u64 = OPENED as u64;
/// Owned copy targets kept per active surface: enough to avoid stalling against in-flight
/// swapchain frames while capping VRAM well below `KEPT_BINDS`.
const COPY_SLOTS: usize = 3;

enum TextureKey {
    Named(String),
    NtHandle(usize),
}

struct CachedTexture {
    surface: usize,
    key: TextureKey,
    /// Keeps `TextureKey::NtHandle` immune to pointer ABA reuse: valid only while live.
    handle_live: Option<Weak<OwnedHandle>>,
    size: [u32; 2],
    format: Format,
    array_size: u32,
    last_import: u64,
    resource: ID3D12Resource,
}

impl CachedTexture {
    fn is_live(&self) -> bool {
        self.handle_live.as_ref().is_none_or(|w| w.strong_count() > 0)
    }

    fn matches(&self, surface: usize, source: &SharedSource) -> bool {
        if self.surface != surface {
            return false;
        }
        match (&self.key, source) {
            (TextureKey::Named(a), SharedSource::Named(b)) => a == b,
            (TextureKey::NtHandle(addr), SharedSource::NtHandle(h)) => {
                *addr == Arc::as_ptr(h) as usize
                    && self
                        .handle_live
                        .as_ref()
                        .is_some_and(|w| w.strong_count() > 0 && std::ptr::eq(w.as_ptr(), Arc::as_ptr(h)))
            }
            _ => false,
        }
    }
}

struct CachedFence {
    surface: usize,
    role: acquire::FenceRole,
    name: String,
    fence: ID3D12Fence,
    /// Whether `Signal` or `Wait` has been queued on this fence.
    signaled: bool,
}

/// `ID3D12Fence` kept alive in a `wgpu` completion callback until the GPU has executed every
/// queued `ID3D12CommandQueue::Signal` referencing it.
struct RetainedFence {
    _fence: ID3D12Fence,
    #[cfg(test)]
    in_flight: Arc<std::sync::atomic::AtomicUsize>,
}

// SAFETY: D3D12 COM objects (`ID3D12Fence`) are free-threaded and `IUnknown::Release` is
// thread-safe per the D3D12 specification.
unsafe impl Send for RetainedFence {}

#[cfg(test)]
impl Drop for RetainedFence {
    fn drop(&mut self) {
        self.in_flight.fetch_sub(1, Ordering::SeqCst);
    }
}

struct PendingSignal {
    surface: usize,
    name: String,
    fence: ID3D12Fence,
    value: u64,
}

pub(crate) struct Importer {
    device: wgpu::Device,
    /// Queue used for shared copies and raw `ID3D12CommandQueue::Signal` calls, kept so
    /// evicted or dropped signaled fences can be retired behind a wgpu submission.
    queue: Option<wgpu::Queue>,
    textures: Vec<CachedTexture>,
    fences: Vec<CachedFence>,
    /// Per-surface monotonic import counter (keyed by `NativeSurface::key()`).
    import_counts: Vec<(usize, u64)>,
    /// Per-surface ring of owned copy targets, sized lazily up to `COPY_SLOTS`.
    copies: Vec<copy::CopyRing>,
    /// Decoded pictures' plane wrappers, by resource: a decoder cycles a few textures. Each goes
    /// once its decoder and every picture in it are gone.
    planes: Vec<(usize, Weak<DecodedPlanes>, [wgpu::Texture; 2])>,
    /// Shared-texture copy commands batched across one `prepare()` call, submitted together in
    /// `flush_batch` so multiple shared surfaces share one `CommandEncoder` and one `queue.submit`.
    pending_copy: Option<wgpu::CommandEncoder>,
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
    pub fn new(device: &wgpu::Device) -> Result<Self, String> {
        // SAFETY: only checks the backend.
        if unsafe { device.as_hal::<Dx12>() }.is_none() {
            return Err("shared textures need wgpu's D3D12 backend".into());
        }
        Ok(Self {
            device: device.clone(),
            queue: None,
            textures: Vec::new(),
            fences: Vec::new(),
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
        })
    }

    /// The two planes of a decoded picture as R8 and RG8 textures over its own resource, once the
    /// decoder's write of `value` is done on the GPU. The wrappers start and stay in the shader
    /// resource state as far as wgpu knows: a shared resource leaves every submission in COMMON
    /// and is promoted to a read state implicitly, so wgpu never transitions it.
    pub fn import_decoded(
        &mut self,
        queue: &wgpu::Queue,
        planes: &Arc<DecodedPlanes>,
        value: u64,
    ) -> Result<[wgpu::Texture; 2], String> {
        // SAFETY: only the raw device is compared.
        let hal = unsafe { self.device.as_hal::<Dx12>() }
            .ok_or("decoded video needs wgpu's D3D12 backend")?;
        if hal.raw_device().as_raw() as usize != planes.device {
            return Err("the video was decoded for another GPU device".into());
        }
        drop(hal);
        let key = planes.resource.as_raw() as usize;
        let textures = match self.planes.iter().find(|(k, live, _)| *k == key && live.strong_count() > 0) {
            Some((_, _, textures)) => textures.clone(),
            None => {
                let [w, h] = planes.size;
                let wrap = |format, width, height, plane| {
                    let desc = pipeline::descriptor(width, height, format);
                    // SAFETY: the resource is a 2D, single-mip NV12 texture of `planes.size` on this
                    // device; plane 0 is `w`x`h` R8, plane 1 is half that in RG8.
                    let hal = unsafe {
                        wgpu::hal::dx12::Device::texture_from_raw(
                            planes.resource.clone(),
                            format,
                            desc.dimension,
                            desc.size,
                            1,
                            1,
                        )
                    }
                    .with_plane_slice(plane);
                    // SAFETY: as above; it is only ever sampled.
                    unsafe {
                        self.device.create_texture_from_hal::<Dx12>(hal, &desc, wgpu::TextureUses::RESOURCE)
                    }
                };
                let textures = [
                    wrap(wgpu::TextureFormat::R8Unorm, w, h, 0),
                    wrap(wgpu::TextureFormat::Rg8Unorm, w / 2, h / 2, 1),
                ];
                self.forget_gone_planes();
                self.planes.push((key, Arc::downgrade(planes), textures.clone()));
                textures
            }
        };
        // SAFETY: the raw queue only gets a wait, ordered before the work that samples the planes.
        let raw = unsafe { queue.as_hal::<Dx12>() }.ok_or("decoded video needs wgpu's D3D12 backend")?;
        // SAFETY: as above; the fence is live and opened on this device.
        unsafe { raw.as_raw().Wait(&planes.fences.ready, value) }
            .map_err(|e| format!("wait for the decoder: {e}"))?;
        Ok(textures)
    }

    /// Copies `frame` into a pooled texture of Rune's own, submits immediately, and signals its
    /// release fence (or defers when an unsignaled fence uses `FenceWaitMode::DeferUntilSignaled`).
    pub fn import(
        &mut self,
        queue: &wgpu::Queue,
        surface: usize,
        frame: &SharedTexture,
    ) -> Result<fence::ImportStep<([wgpu::Texture; 2], Option<Arc<()>>)>, String> {
        let copied = self.import_batched(queue, surface, frame);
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
        queue: &wgpu::Queue,
        surface: usize,
        frame: &SharedTexture,
    ) -> Result<fence::ImportStep<([wgpu::Texture; 2], Option<Arc<()>>)>, String> {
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
            Some((name, value)) => {
                Some((self.fence(surface, name, acquire::FenceRole::Release)?, name.to_owned(), value))
            }
            None => {
                let retired = self.take_surface_fences(surface, acquire::FenceRole::Release, None);
                self.pending_retire.extend(retired);
                None
            }
        };
        let copied = self.encode_copy(surface, import_gen, frame);
        if copied.is_ok() {
            if let Some(guard) = release {
                self.pending_releases.push(guard);
            }
            if let Some(lease) = slot_lease {
                self.pending_leases.push(lease);
            }
            if let Some(w) = wait {
                if w.name.is_none() {
                    self.pending_retire.push(self.wrap_retained(w.fence.clone()));
                }
                self.pending_waits.push(w);
            }
        }
        if let Some((fence, name, value)) = fence {
            self.pending_signals.push(PendingSignal { surface, name, fence, value });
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
            fence::WinFenceKind::Named(name) => {
                (self.fence(surface, name, acquire::FenceRole::Acquire)?, Some(name.clone()))
            }
            fence::WinFenceKind::Handle(h) => {
                let retired = self.take_surface_fences(surface, acquire::FenceRole::Acquire, None);
                self.pending_retire.extend(retired);
                (acquire::open_handle_fence(&self.device, h)?, None)
            }
        };
        let done = acquire::is_fence_completed(&d3d, acq.value)?;
        match fence::resolve_wait_strategy(true, done, acq.mode, true) {
            fence::WaitStrategy::ReadyNow => Ok(fence::ImportStep::Ready(None)),
            fence::WaitStrategy::DeferOffThread => {
                Ok(fence::ImportStep::Deferred(acquire::make_wait_step(d3d, acq.value)))
            }
            fence::WaitStrategy::GpuWait => Ok(fence::ImportStep::Ready(Some(acquire::PendingWait {
                surface,
                name,
                fence: d3d,
                value: acq.value,
            }))),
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
        queue: Option<&wgpu::Queue>,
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
        // moved its own COM reference into a `wgpu::Texture` retained by wgpu until completion.
        self.textures.retain(|e| e.is_live() && is_live_shared(e.surface));
        self.copies.retain(|c| is_live_shared(c.surface));
        self.import_counts.retain(|(surface, _)| is_live_shared(*surface));
        let mut i = 0;
        while i < self.fences.len() {
            if is_live_shared(self.fences[i].surface) {
                i += 1;
            } else {
                let evicted = self.fences.remove(i);
                if evicted.signaled {
                    self.pending_retire.push(self.wrap_retained(evicted.fence));
                }
            }
        }
        self.planes.len() + self.textures.len() + self.copies.len() < before
    }

    fn flush_batch(&mut self, queue: Option<&wgpu::Queue>) -> Vec<(usize, String)> {
        let queue = queue.or(self.queue.as_ref());
        let encoder = self.pending_copy.take();
        let waits = std::mem::take(&mut self.pending_waits);
        let mut retired = std::mem::take(&mut self.pending_retire);
        let releases = std::mem::take(&mut self.pending_releases);
        let leases = std::mem::take(&mut self.pending_leases);
        let signals = std::mem::take(&mut self.pending_signals);
        let mut errors = Vec::new();
        let mut submitted_retire = false;
        if let Some(encoder) = encoder {
            let (waited_named, wait_errs) = acquire::issue_queue_waits(queue, waits);
            errors.extend(wait_errs);
            for (s, n, f) in waited_named {
                if let Some(e) = self.fences.iter_mut().rev().find(|e| {
                    e.surface == s && e.role == acquire::FenceRole::Acquire && e.name == n
                }) {
                    e.signaled = true;
                } else {
                    retired.push(self.wrap_retained(f));
                }
            }
            if !retired.is_empty() || !releases.is_empty() || !leases.is_empty() {
                encoder.on_submitted_work_done(move || {
                    drop(retired);
                    drop(releases);
                    drop(leases);
                });
                submitted_retire = true;
            }
            if let Some(queue) = queue {
                queue.submit([encoder.finish()]);
                #[cfg(test)]
                {
                    self.submits += 1;
                }
            }
        } else {
            drop((waits, releases, leases));
            if !retired.is_empty() {
                submitted_retire = retire_fences_on(&self.device, queue, retired);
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
            // SAFETY: the raw queue only gets Signal calls, ordered after work wgpu already submitted.
            let raw_queue = queue.and_then(|q| unsafe { q.as_hal::<Dx12>() });
            for sig in signals {
                let Some(hal) = raw_queue.as_ref() else {
                    errors.push((sig.surface, "shared textures need wgpu's D3D12 backend".into()));
                    continue;
                };
                // SAFETY: `sig.fence` is a live shared fence opened on this device.
                if let Err(e) = unsafe { hal.as_raw().Signal(&sig.fence, sig.value) } {
                    errors.push((sig.surface, format!("signal release fence: {e}")));
                    continue;
                }
                if let Some(entry) = self.fences.iter_mut().rev().find(|e| {
                    e.surface == sig.surface
                        && e.role == acquire::FenceRole::Release
                        && e.name == sig.name
                }) {
                    entry.signaled = true;
                } else {
                    // Surface was evicted (e.g. copy failed) after opening this fence: retire
                    // the signaled fence strictly after this Signal.
                    post_signal_retire.push(self.wrap_retained(sig.fence));
                }
            }
        }
        if !post_signal_retire.is_empty() && retire_fences_on(&self.device, queue, post_signal_retire) {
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

    fn wrap_retained(&self, fence: ID3D12Fence) -> RetainedFence {
        #[cfg(test)]
        {
            self.in_flight_fences.fetch_add(1, Ordering::SeqCst);
            RetainedFence { _fence: fence, in_flight: self.in_flight_fences.clone() }
        }
        #[cfg(not(test))]
        RetainedFence { _fence: fence }
    }

    fn take_surface_fences(
        &mut self,
        surface: usize,
        role: acquire::FenceRole,
        keep_name: Option<&str>,
    ) -> Vec<RetainedFence> {
        let mut retired = Vec::new();
        let mut i = 0;
        while i < self.fences.len() {
            if self.fences[i].surface == surface
                && self.fences[i].role == role
                && keep_name != Some(self.fences[i].name.as_str())
            {
                let evicted = self.fences.remove(i);
                if evicted.signaled {
                    retired.push(self.wrap_retained(evicted.fence));
                }
            } else {
                i += 1;
            }
        }
        retired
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
        frame: &SharedTexture,
    ) -> Result<([wgpu::Texture; 2], Option<Arc<()>>), String> {
        let fmt = frame.format();
        if matches!(fmt, Format::P010Video | Format::P010Full)
            && !pipeline::supports_16bit_unorm(&self.device)
        {
            return Err(
                "10-bit P010 import requires wgpu::Features::TEXTURE_FORMAT_16BIT_NORM on wgpu devices"
                    .into(),
            );
        }
        let (resource, array_size) = self.texture(surface, import_gen, frame)?;
        let (owned, lease) = copy::acquire_copy_slot(
            &self.device,
            &mut self.copies,
            &mut self.needs_poll,
            surface,
            frame.size(),
            fmt,
        );
        let encoder = self.pending_copy.get_or_insert_with(|| {
            self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("shared texture copy"),
            })
        });
        copy::encode_resource_copy(
            &self.device,
            encoder,
            resource,
            frame.size(),
            fmt,
            array_size,
            frame.array_slice_index(),
            &owned,
        );
        Ok((owned, lease))
    }

    fn texture(
        &mut self,
        surface: usize,
        import_gen: u64,
        frame: &SharedTexture,
    ) -> Result<(ID3D12Resource, u32), String> {
        let size = frame.size();
        let fmt = frame.format();
        let slice = frame.array_slice_index();
        // Drop dead NT handles, mismatched sizes/formats on this surface, or stale entries.
        let before = self.textures.len();
        self.textures.retain(|e| {
            e.is_live()
                && (e.surface != surface
                    || (e.size == size
                        && e.format == fmt
                        && import_gen.saturating_sub(e.last_import) <= STALE_IMPORTS))
        });
        if self.textures.len() < before {
            self.needs_poll = true;
        }
        if let Some(i) = self.textures.iter().position(|e| e.matches(surface, frame.source())) {
            let array_size = self.textures[i].array_size;
            if slice >= array_size {
                return Err(format!(
                    "shared texture array slice {slice} out of bounds for array size {array_size}"
                ));
            }
            let mut entry = self.textures.remove(i);
            entry.last_import = import_gen;
            let resource = entry.resource.clone();
            self.textures.push(entry);
            return Ok((resource, array_size));
        }
        let (resource, key, handle_live, label): (ID3D12Resource, TextureKey, Option<Weak<OwnedHandle>>, String) =
            match frame.source() {
                SharedSource::Named(name) => (
                    self.open(name)?,
                    TextureKey::Named(name.clone()),
                    None,
                    format!("{name:?}"),
                ),
                SharedSource::NtHandle(handle) => (
                    self.open_handle(handle)?,
                    TextureKey::NtHandle(Arc::as_ptr(handle) as usize),
                    Some(Arc::downgrade(handle)),
                    "NT handle".to_owned(),
                ),
            };
        // SAFETY: a plain query on a live resource.
        let desc = unsafe { resource.GetDesc() };
        let array_size = u32::from(desc.DepthOrArraySize);
        format::validate_shared_resource_desc(
            desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            desc.Width,
            desc.Height,
            array_size,
            u32::from(desc.MipLevels),
            desc.SampleDesc.Count,
            desc.Format.0,
            size,
            fmt,
            slice,
            &label,
        )?;
        if self.textures.len() >= OPENED {
            self.textures.remove(0);
            self.needs_poll = true;
        }
        self.textures.push(CachedTexture {
            surface,
            key,
            handle_live,
            size,
            format: fmt,
            array_size,
            last_import: import_gen,
            resource: resource.clone(),
        });
        Ok((resource, array_size))
    }

    fn fence(&mut self, surface: usize, name: &str, role: acquire::FenceRole) -> Result<ID3D12Fence, String> {
        if let Some(i) = self
            .fences
            .iter()
            .position(|e| e.surface == surface && e.role == role && e.name == name)
        {
            let entry = self.fences.remove(i);
            let fence = entry.fence.clone();
            self.fences.push(entry);
            return Ok(fence);
        }
        let fence: ID3D12Fence = self.open(name)?;
        let mut retired = self.take_surface_fences(surface, role, Some(name));
        if self.fences.len() >= OPENED {
            let evicted = self.fences.remove(0);
            if evicted.signaled {
                retired.push(self.wrap_retained(evicted.fence));
            }
        }
        self.pending_retire.extend(retired);
        self.fences.push(CachedFence {
            surface,
            role,
            name: name.to_owned(),
            fence: fence.clone(),
            signaled: false,
        });
        Ok(fence)
    }

    fn open<T: Interface>(&self, name: &str) -> Result<T, String> {
        // SAFETY: only the raw device is borrowed, for the calls below.
        let hal = unsafe { self.device.as_hal::<Dx12>() }
            .ok_or("shared textures need wgpu's D3D12 backend")?;
        let device: &ID3D12Device = hal.raw_device();
        // SAFETY: opens a named shared object; the handle is closed once the object holds its
        // own reference.
        let handle: HANDLE =
            unsafe { device.OpenSharedHandleByName(&HSTRING::from(name), GENERIC_ALL.0) }
                .map_err(|e| format!("open shared {name:?}: {e}"))?;
        let mut object: Option<T> = None;
        // SAFETY: `handle` is the live handle opened above; `object` receives a new reference.
        let opened = unsafe { device.OpenSharedHandle(handle, &mut object) };
        // SAFETY: `handle` is ours and closed once; the opened object keeps the resource alive.
        unsafe { CloseHandle(handle) }.ok();
        opened.map_err(|e| format!("open shared {name:?}: {e}"))?;
        object.ok_or_else(|| format!("open shared {name:?}: no object"))
    }

    fn open_handle<T: Interface>(&self, handle: &OwnedHandle) -> Result<T, String> {
        // SAFETY: only the raw device is borrowed, for `OpenSharedHandle`.
        let hal = unsafe { self.device.as_hal::<Dx12>() }
            .ok_or("shared textures need wgpu's D3D12 backend")?;
        let device: &ID3D12Device = hal.raw_device();
        let mut object: Option<T> = None;
        // SAFETY: `handle` is a live kernel handle owned by `OwnedHandle`; `OpenSharedHandle`
        // takes its own internal reference on success and does not close `handle`.
        unsafe { device.OpenSharedHandle(HANDLE(handle.as_raw_handle()), &mut object) }
            .map_err(|e| format!("open shared NT handle: {e}"))?;
        object.ok_or_else(|| "open shared NT handle: no object".into())
    }
}

/// Keeps `retired` fences alive until an empty wgpu submission placed strictly after every
/// earlier raw `ID3D12CommandQueue::Signal` completes on the GPU.
fn retire_fences_on(
    device: &wgpu::Device,
    queue: Option<&wgpu::Queue>,
    retired: Vec<RetainedFence>,
) -> bool {
    if retired.is_empty() {
        return false;
    }
    let Some(queue) = queue else {
        return false;
    };
    let encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("retire shared fences"),
    });
    encoder.on_submitted_work_done(move || drop(retired));
    queue.submit([encoder.finish()]);
    true
}

impl Importer {
    /// Logical bytes and plane count of unleased copy-ring destination textures (`in_use == 0`).
    pub(super) fn idle_pool_residency(&self) -> (u64, u32) {
        self.copies.iter().flat_map(|r| &r.slots).filter(|s| s.in_use.strong_count() == 0)
            .flat_map(|s| &s.textures).filter(|t| t.width() > 1 || t.height() > 1)
            .fold((0u64, 0u32), |(b, n), t| {
                let bpp = u64::from(t.format().block_copy_size(None).unwrap_or(4));
                (b.saturating_add(u64::from(t.width()).saturating_mul(u64::from(t.height())).saturating_mul(bpp)), n.saturating_add(1))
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
        self.copies.iter().map(|c| (c.surface, c.size, c.slots.len())).collect()
    }

    pub(super) fn submit_count(&self) -> usize {
        self.submits
    }
}

#[cfg(test)]
#[path = "windows_tests.rs"]
mod tests;