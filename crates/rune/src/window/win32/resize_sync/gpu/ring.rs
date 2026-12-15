//! Shared D3D12-to-D3D11 drag render targets and the bounded capacited ring that owns them.

use rune_gpu::d3d11_interop::{SharedRenderTarget, create_shared_render_target, d3d12_device_luid};
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;

use super::{DragDevice, RING_SLOTS, dxgi_format_for, grow_capacity};

/// One D3D12-rendered, D3D11-readable shared 2D texture wrapped as a `wgpu::Texture`.
pub(crate) struct SharedDragTarget {
    pub(crate) wgpu_texture: rune_gpu::Texture,
    pub(crate) view: rune_gpu::TextureView,
    pub(crate) d3d11_texture: ID3D11Texture2D,
    /// Allocated capacity `(width, height)` in pixels (`>= frame_size`).
    #[cfg(test)]
    pub(crate) size: (u32, u32),
    pub(crate) format: rune_gpu::TextureFormat,
    #[cfg(test)]
    pub(in crate::window::win32::resize_sync) dxgi_format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
}

impl SharedDragTarget {
    /// Creates a shared render-target texture of `size` and `format` on `device`, opens it on
    /// `drag`'s D3D11 device, and wraps the D3D12 resource as a `wgpu::Texture`.
    pub(crate) fn new(
        device: &rune_gpu::Device,
        drag: &DragDevice,
        size: (u32, u32),
        format: rune_gpu::TextureFormat,
    ) -> Result<Self, String> {
        let dxgi_format = dxgi_format_for(format)?;
        let (d3d12, _) =
            d3d12_device_luid(device).ok_or_else(|| "drag resize sync requires D3D12".to_owned())?;
        let SharedRenderTarget { d3d12: resource12, d3d11: d3d11_texture, .. } =
            create_shared_render_target(&d3d12, &drag.d3d11.device1, size, dxgi_format)?;
        let extent = rune_gpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 };
        let desc = rune_gpu::TextureDescriptor {
            label: Some("rune drag resize shared"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format,
            usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT
                | rune_gpu::TextureUsages::COPY_SRC
                | rune_gpu::TextureUsages::COPY_DST,
            view_formats: &[],
        };
        // SAFETY: `resource12` is a single-mip, single-sample 2D texture created on `device`'s
        // raw D3D12 device with matching `size` and `format`, starting in `COMMON` (which wgpu's
        // DX12 backend models as `TextureUses::PRESENT`).
        let wgpu_texture = unsafe {
            let hal = rune_gpu::hal::dx12::Device::texture_from_raw(
                resource12,
                desc.format,
                desc.dimension,
                desc.size,
                desc.mip_level_count,
                desc.sample_count,
            );
            device.create_texture_from_hal::<rune_gpu::hal::api::Dx12>(
                hal,
                &desc,
                rune_gpu::TextureUses::PRESENT,
            )
        };
        let view = wgpu_texture.create_view(&rune_gpu::TextureViewDescriptor::default());
        Ok(Self {
            wgpu_texture,
            view,
            d3d11_texture,
            #[cfg(test)]
            size,
            format,
            #[cfg(test)]
            dxgi_format,
        })
    }

    /// Transitions the shared texture back to `COMMON` (`TextureUses::PRESENT`) at the end of a
    /// D3D12 command encoder so render-target caches flush before D3D11 reads it.
    pub(crate) fn transition_for_d3d11(&self, encoder: &mut rune_gpu::CommandEncoder) {
        encoder.transition_resources(
            std::iter::empty(),
            std::iter::once(rune_gpu::TextureTransition {
                texture: &self.wgpu_texture,
                selector: None,
                state: rune_gpu::TextureUses::PRESENT,
            }),
        );
    }
}

/// One slot of [`DragTargetRing`], pairing a shared texture with its last D3D11 release fence.
pub(crate) struct DragSlot {
    pub(crate) target: SharedDragTarget,
    pub(crate) last_release: u64,
}

/// Bounded 2-slot capacited ring of shared drag render targets.
#[derive(Default)]
pub(crate) struct DragTargetRing {
    slots: [Option<DragSlot>; RING_SLOTS],
    next_slot: usize,
    capacity: Option<(u32, u32)>,
    format: Option<rune_gpu::TextureFormat>,
    exact: bool,
    #[cfg(test)]
    pub(in crate::window::win32::resize_sync) allocations: u64,
}

impl DragTargetRing {
    /// Acquires the next slot covering `size` and `format`. Reuses existing capacited textures
    /// without allocation whenever `capacity >= size` and `format` matches.
    pub(crate) fn acquire_slot(
        &mut self,
        device: &rune_gpu::Device,
        drag: &DragDevice,
        size: (u32, u32),
        format: rune_gpu::TextureFormat,
        exact: bool,
    ) -> Result<(usize, &DragSlot), String> {
        let max_dim = device.limits().max_texture_dimension_2d.max(1);
        let compatible = self.format == Some(format)
            && self.exact == exact
            && match self.capacity {
                Some(cap) if exact => cap == size,
                Some(cap) => cap.0 >= size.0 && cap.1 >= size.1,
                None => false,
            };
        if !compatible {
            let prev_cap = if self.format == Some(format) && !exact && !self.exact {
                self.capacity
            } else {
                None
            };
            let next_cap = grow_capacity(prev_cap, size, max_dim, exact);
            self.slots = [None, None];
            self.capacity = Some(next_cap);
            self.format = Some(format);
            self.exact = exact;
            self.next_slot = 0;
        }
        let cap = self.capacity.ok_or("drag target ring capacity missing")?;
        let idx = self.next_slot;
        self.next_slot = (self.next_slot + 1) % RING_SLOTS;
        if self.slots[idx].is_none() {
            let target = SharedDragTarget::new(device, drag, cap, format)?;
            #[cfg(test)]
            { self.allocations += 1; }
            self.slots[idx] = Some(DragSlot { target, last_release: 0 });
        }
        let slot = self.slots[idx].as_ref().ok_or("drag target slot missing")?;
        Ok((idx, slot))
    }

    /// Borrows slot `idx` after it was acquired.
    pub(crate) fn slot(&self, idx: usize) -> Option<&DragSlot> {
        self.slots.get(idx)?.as_ref()
    }

    /// Records the D3D11 release-fence value for the copy that just read slot `idx`.
    pub(crate) fn note_release(&mut self, idx: usize, release_value: u64) {
        if let Some(slot) = self.slots.get_mut(idx).and_then(Option::as_mut) {
            slot.last_release = release_value;
        }
    }

    /// Whether zero shared textures are currently allocated.
    #[cfg(test)]
    pub(in crate::window::win32::resize_sync) fn is_empty(&self) -> bool {
        self.slots.iter().all(Option::is_none)
    }

    /// Current allocated texture capacity, if any.
    #[cfg(test)]
    pub(in crate::window::win32::resize_sync) fn capacity(&self) -> Option<(u32, u32)> {
        self.capacity
    }
}
