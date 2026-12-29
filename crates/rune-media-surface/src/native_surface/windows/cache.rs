//! Cached D3D12 shared texture/fence lookup, NT handle opening, and GPU-ordered fence retirement.

#![allow(unsafe_code)]

use super::Importer;
use super::acquire;
use super::copy::{self, CachedSourceTextures};
use super::direct::FenceSignalGate;
use super::format;
use super::shared::{SharedSource, SharedTexture};
use crate::native_surface::Format;
use rune_gpu::win_com::{
    D3D12_RESOURCE_DIMENSION_TEXTURE2D, DxWrapper, ID3D12Device, ID3D12Fence, ID3D12Resource,
    wide_nul,
};
use rune_win32::Win32::Foundation::{CloseHandle, GENERIC_ALL, HANDLE};
use std::os::windows::io::{AsRawHandle, OwnedHandle};
#[cfg(test)]
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};

/// How many opened textures and fences an importer keeps across active surfaces (matches 5-slot
/// producer rings plus 1 spare slot without pinning 16 full-resolution WDDM shared commits).
const OPENED: usize = 6;
/// Imports on one surface without touching a cached shared texture before it is considered
/// abandoned (e.g. a producer recreated handles at the same dimensions). Matches `OPENED` so
/// producers cycling up to 6 ring textures stay cached without reopening every frame.
pub(super) const STALE_IMPORTS: u64 = OPENED as u64;

pub(super) enum TextureKey {
    Named(String),
    NtHandle(usize),
}

pub(super) struct ResolvedTexture {
    pub(super) textures: CachedSourceTextures,
    pub(super) array_size: u32,
    pub(super) cache_hit: bool,
}

pub(super) struct CachedTexture {
    pub(super) surface: usize,
    pub(super) key: TextureKey,
    /// Whether `source_textures` holds a direct-sample (`TEXTURE_BINDING`) wrapper rather than a
    /// `COPY_SRC` wrapper. Part of the cache key so direct and copy paths never share wrappers.
    pub(super) direct: bool,
    /// Whether the opened `ID3D12Resource` descriptor satisfies direct-sampling eligibility.
    direct_eligible: bool,
    /// Keeps `TextureKey::NtHandle` immune to pointer ABA reuse: valid only while live.
    handle_live: Option<Weak<OwnedHandle>>,
    size: [u32; 2],
    format: Format,
    array_size: u32,
    last_import: u64,
    resource: ID3D12Resource,
    source_textures: CachedSourceTextures,
}

impl CachedTexture {
    pub(super) fn is_live(&self) -> bool {
        self.handle_live
            .as_ref()
            .is_none_or(|w| w.strong_count() > 0)
    }

    fn matches(&self, surface: usize, source: &SharedSource, direct: bool) -> bool {
        if self.surface != surface || self.direct != direct {
            return false;
        }
        match (&self.key, source) {
            (TextureKey::Named(a), SharedSource::Named(b)) => a == b,
            (TextureKey::NtHandle(addr), SharedSource::NtHandle(h)) => {
                *addr == Arc::as_ptr(h).addr()
                    && self.handle_live.as_ref().is_some_and(|w| {
                        w.strong_count() > 0 && std::ptr::eq(w.as_ptr(), Arc::as_ptr(h))
                    })
            }
            _ => false,
        }
    }
}

pub(super) struct CachedFence {
    pub(super) surface: usize,
    pub(super) role: acquire::FenceRole,
    pub(super) name: String,
    pub(super) fence: ID3D12Fence,
    pub(super) gate: Arc<FenceSignalGate>,
    /// Whether `Signal` or `Wait` has been queued on this fence.
    pub(super) signaled: bool,
}

/// `ID3D12Fence` kept alive in a `wgpu` completion callback until the GPU has executed every
/// queued `ID3D12CommandQueue::Signal` referencing it.
pub(super) struct RetainedFence {
    _fence: ID3D12Fence,
    #[cfg(test)]
    in_flight: Arc<std::sync::atomic::AtomicUsize>,
}

impl RetainedFence {
    pub(super) fn new(
        fence: ID3D12Fence,
        #[cfg(test)] in_flight: Arc<std::sync::atomic::AtomicUsize>,
    ) -> Self {
        Self {
            _fence: fence,
            #[cfg(test)]
            in_flight,
        }
    }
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

impl Importer {
    pub(super) fn wrap_retained(&self, fence: ID3D12Fence) -> RetainedFence {
        #[cfg(test)]
        {
            self.in_flight_fences.fetch_add(1, Ordering::SeqCst);
            RetainedFence {
                _fence: fence,
                in_flight: self.in_flight_fences.clone(),
            }
        }
        #[cfg(not(test))]
        RetainedFence { _fence: fence }
    }

    pub(super) fn mark_fence_signaled(
        &mut self,
        surface: usize,
        role: acquire::FenceRole,
        name: &str,
        fence: ID3D12Fence,
        retire: &mut Vec<RetainedFence>,
    ) {
        if let Some(entry) = self
            .fences
            .iter_mut()
            .rev()
            .find(|e| e.surface == surface && e.role == role && e.name == name)
        {
            entry.signaled = true;
        } else {
            retire.push(self.wrap_retained(fence));
        }
    }

    pub(super) fn take_surface_fences(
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
                if let Some(evicted) = self.fences.remove(i)
                    && evicted.signaled
                {
                    retired.push(self.wrap_retained(evicted.fence));
                }
            } else {
                i += 1;
            }
        }
        retired
    }

    pub(super) fn texture(
        &mut self,
        surface: usize,
        import_gen: u64,
        frame: &SharedTexture,
        want_direct: bool,
    ) -> Result<ResolvedTexture, String> {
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
        if let Some(i) = self
            .textures
            .iter()
            .position(|e| e.matches(surface, frame.source(), want_direct))
        {
            return self.touch_cached_texture(i, import_gen, slice);
        }
        // If the handle is already open in the opposite mode, reuse an ineligible copy entry on
        // direct-sample fallback without reopening; otherwise clone the COM handle and build a
        // separate wrapper keyed by `direct` so direct and copy paths never share state.
        let reused = if let Some(i) = self
            .textures
            .iter()
            .position(|e| e.matches(surface, frame.source(), !want_direct))
        {
            if want_direct && !self.textures[i].direct_eligible {
                return self.touch_cached_texture(i, import_gen, slice);
            }
            let entry = &self.textures[i];
            Some((entry.resource.clone(), entry.array_size, entry.direct_eligible))
        } else {
            None
        };
        let (key, handle_live) = match frame.source() {
            SharedSource::Named(name) => (TextureKey::Named(name.clone()), None),
            SharedSource::NtHandle(handle) => (
                TextureKey::NtHandle(Arc::as_ptr(handle).addr()),
                Some(Arc::downgrade(handle)),
            ),
        };
        let (resource, array_size, direct_eligible) = if let Some((res, array_size, eligible)) =
            reused
        {
            if slice >= array_size {
                return Err(format!(
                    "shared texture array slice {slice} out of bounds for array size {array_size}"
                ));
            }
            (res, array_size, eligible)
        } else {
            let (resource, label): (ID3D12Resource, String) = match frame.source() {
                SharedSource::Named(name) => (self.open(name)?, format!("{name:?}")),
                SharedSource::NtHandle(handle) => {
                    (self.open_handle(handle)?, "NT handle".to_owned())
                }
            };
            // SAFETY: a plain query on a live resource.
            let desc = unsafe { resource.GetDesc() };
            let is_tex2d = desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D;
            let array_size = u32::from(desc.DepthOrArraySize);
            let mip_levels = u32::from(desc.MipLevels);
            format::validate_shared_resource_desc(
                is_tex2d,
                desc.Width,
                desc.Height,
                array_size,
                mip_levels,
                desc.SampleDesc.Count,
                desc.Format.0,
                size,
                fmt,
                slice,
                &label,
            )?;
            let eligible = format::is_direct_sample_eligible(
                fmt,
                is_tex2d,
                array_size,
                0,
                mip_levels,
                desc.SampleDesc.Count,
                desc.Flags.0,
                desc.Layout.0,
            );
            (resource, array_size, eligible)
        };
        let use_direct = want_direct && direct_eligible;
        let source_textures = if use_direct {
            copy::wrap_direct_resource(&self.device, &resource, size, fmt)
        } else {
            copy::wrap_shared_resource(&self.device, &resource, size, fmt, array_size)
        };
        #[cfg(test)]
        {
            self.source_wraps += 1;
        }
        if self.textures.len() >= OPENED {
            self.textures.pop_front();
            self.needs_poll = true;
        }
        self.textures.push_back(CachedTexture {
            surface,
            key,
            direct: use_direct,
            direct_eligible,
            handle_live,
            size,
            format: fmt,
            array_size,
            last_import: import_gen,
            resource,
            source_textures: source_textures.clone(),
        });
        Ok(ResolvedTexture {
            textures: source_textures,
            array_size,
            cache_hit: false,
        })
    }

    fn touch_cached_texture(
        &mut self,
        i: usize,
        import_gen: u64,
        slice: u32,
    ) -> Result<ResolvedTexture, String> {
        let array_size = self.textures[i].array_size;
        if slice >= array_size {
            return Err(format!(
                "shared texture array slice {slice} out of bounds for array size {array_size}"
            ));
        }
        self.textures[i].last_import = import_gen;
        let textures = self.textures[i].source_textures.clone();
        if i + 1 < self.textures.len()
            && let Some(entry) = self.textures.remove(i)
        {
            self.textures.push_back(entry);
        }
        Ok(ResolvedTexture {
            textures,
            array_size,
            cache_hit: true,
        })
    }

    pub(super) fn fence(
        &mut self,
        surface: usize,
        name: &str,
        role: acquire::FenceRole,
    ) -> Result<ID3D12Fence, String> {
        self.fence_with_gate(surface, name, role).map(|(f, _)| f)
    }

    pub(super) fn fence_with_gate(
        &mut self,
        surface: usize,
        name: &str,
        role: acquire::FenceRole,
    ) -> Result<(ID3D12Fence, Arc<FenceSignalGate>), String> {
        if let Some(i) = self
            .fences
            .iter()
            .position(|e| e.surface == surface && e.role == role && e.name == name)
        {
            let fence = self.fences[i].fence.clone();
            let gate = self.fences[i].gate.clone();
            if i + 1 < self.fences.len()
                && let Some(entry) = self.fences.remove(i)
            {
                self.fences.push_back(entry);
            }
            return Ok((fence, gate));
        }
        let fence: ID3D12Fence = self.open(name)?;
        let gate = Arc::new(FenceSignalGate::default());
        let mut retired = self.take_surface_fences(surface, role, Some(name));
        if self.fences.len() >= OPENED
            && let Some(evicted) = self.fences.pop_front()
            && evicted.signaled
        {
            retired.push(self.wrap_retained(evicted.fence));
        }
        self.pending_retire.extend(retired);
        self.fences.push_back(CachedFence {
            surface,
            role,
            name: name.to_owned(),
            fence: fence.clone(),
            gate: gate.clone(),
            signaled: false,
        });
        Ok((fence, gate))
    }

    fn open<T: DxWrapper>(&self, name: &str) -> Result<T, String> {
        let device: &ID3D12Device = self
            .device
            .try_raw_d3d12_device()
            .ok_or("shared textures need Rune's D3D12 backend")?;
        let wide = wide_nul(name);
        // SAFETY: opens a named shared object; the handle is closed once the object holds its
        // own reference.
        let handle: HANDLE =
            unsafe { device.OpenSharedHandleByName(wide.as_ptr(), GENERIC_ALL) }
                .map_err(|e| open_shared_err(name, &e))?;
        let mut object: Option<T> = None;
        // SAFETY: `handle` is the live handle opened above; `object` receives a new reference.
        let opened = unsafe { device.OpenSharedHandle(handle, &mut object) };
        // SAFETY: `handle` is ours and closed once; the opened object keeps the resource alive.
        unsafe { CloseHandle(handle) };
        opened.map_err(|e| open_shared_err(name, &e))?;
        object.ok_or_else(|| open_shared_err(name, &"no object"))
    }

    fn open_handle<T: DxWrapper>(&self, handle: &OwnedHandle) -> Result<T, String> {
        let device: &ID3D12Device = self
            .device
            .try_raw_d3d12_device()
            .ok_or("shared textures need Rune's D3D12 backend")?;
        let mut object: Option<T> = None;
        // SAFETY: `handle` is a live kernel handle owned by `OwnedHandle`; `OpenSharedHandle`
        // takes its own internal reference on success and does not close `handle`.
        unsafe { device.OpenSharedHandle(handle.as_raw_handle(), &mut object) }
            .map_err(|e| format!("open shared NT handle: {e}"))?;
        object.ok_or_else(|| "open shared NT handle: no object".into())
    }
}

/// Formats a failure to open the named shared object `name`; outlined off the import path.
#[cold]
#[inline(never)]
fn open_shared_err(name: &str, why: &dyn std::fmt::Display) -> String {
    format!("open shared {name:?}: {why}")
}

/// Keeps `retired` fences alive until an empty wgpu submission placed strictly after every
/// earlier raw `ID3D12CommandQueue::Signal` completes on the GPU.
pub(super) fn retire_fences_on(
    device: &rune_gpu::Device,
    queue: Option<&rune_gpu::Queue>,
    retired: Vec<RetainedFence>,
) -> bool {
    if retired.is_empty() {
        return false;
    }
    let Some(queue) = queue else {
        return false;
    };
    let encoder = device.create_command_encoder(&rune_gpu::CommandEncoderDescriptor {
        label: Some("retire shared fences"),
    });
    encoder.on_submitted_work_done(move || drop(retired));
    queue.submit([encoder.finish()]);
    true
}
