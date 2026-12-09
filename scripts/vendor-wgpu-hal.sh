#!/usr/bin/env bash
# Re-makes vendor/wgpu-hal: the wgpu-hal crate exactly as published on crates.io at <version>, plus
# vendor/wgpu-hal.patch (`dx12::Instance::expose_adapter` (validated via `EnumAdapterByLuid`, plus pre-`CreateSwapChainFor*` `EnumAdapterByLuid` guard in `dx12::Surface::configure`), which `gpu/pick.rs` uses to hand wgpu the one
# adapter it picked through DXGI; FXC loaded on first use; `Surface::set_present_rects`, partial presents;
# Windows system DLLs loaded with `LOAD_LIBRARY_SEARCH_SYSTEM32`; a removed device's work stays pending,
# never finished; GPU-written drain markers on software adapters so releasing a removed WARP device waits for queued command lists;
# a Metal device lost when a command buffer fails, with the fence of gfx-rs/wgpu#10570 and #10875; Metal MSL version capping to 3.1 on non-Metal3 GPUs with monotonic runtime downgrade down to 2.3 on `newLibraryWithSource` compiler rejection; Linux `vulkan::Instance::with_direct_drivers` for exclusive `VK_LUNARG_direct_driver_loading`; optional Vulkan 1.1+ `VK_EXT_queue_family_foreign` device extension for dmabuf ownership transfers; GLES lazy shader compile-status checks and opt-in `KHR_parallel_shader_compile` deferred program links; Vulkan swapchain semaphore Drop-owned destruction after submit-time Device::Lost; process-wide serialization of DX12 CreatePipelineState/CreateGraphicsPipelineState/CreateComputePipelineState against the dxilconv.dll PassRegistry race; DX12 DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING enabled only for PresentMode::Immediate and honoring the CheckFeatureSupport boolean; DX12 Present1 dirty-rect Vec reuse; DX12 ID3D12CommandAllocator spike-cooldown recreation in CommandEncoder::reset_all (disabled on NVIDIA 0x10DE where WC32 is a monotonic device-lifetime ring); DX12 lazy ID3D12GraphicsCommandList encoding (Empty elision, deferred Close, BarriersOnly absorption into preceding open lists, and lazy Queue::barrier_pool coalescing for standalone barrier runs); DX12 Queue::submit immediate temp_lists clear with 64-slot hysteresis shrink; DX12 committed host-visible buffers (CpuToGpu/GpuToCpu via CreateCommittedResource, keeping GpuOnly placed), weak-cached shared internal sampler index buffers on dx12::Device, and SamplerHeap 2048 clamp (D3D12_MAX_SHADER_VISIBLE_SAMPLER_HEAP_SIZE); Vulkan command pool trimming in CommandEncoder::reset_all with single-buffer allocation, pool recreation on shrink, and single-buffer PoolTrimState spike cooldown (peak >= 512, current <= peak / 4 over 32 consecutive resets, falling back to freeing unused buffers and vkTrimCommandPool via VK_KHR_maintenance1 or Vulkan 1.1, gfx-rs/wgpu#10880); Vulkan dedicated host-visible buffers (>= 256 KiB CpuToGpu/GpuToCpu via AllocationScheme::DedicatedBuffer when Vulkan 1.1+ or VK_KHR_dedicated_allocation is active, capped at (maxMemoryAllocationCount / 8).min(512) with GpuAllocatorManaged fallback and allocation cleanup on bind_buffer_memory error); optional VK_KHR_incremental_present with vulkan::Surface::{presents_rects, set_present_rects(&[[i32; 4]])} chaining VkPresentRegionsKHR on vkQueuePresentKHR; `vulkan::Instance::create_surface_from_wayland` mapping `vkCreateWaylandSurfaceKHR` errors to `InstanceError::with_source` instead of panicking). Run it when wgpu is bumped, then build: a patch
# that no longer applies fails here, and the function goes back in by hand. If upstream wgpu takes
# the function, delete vendor/ and the `[patch.crates-io]` entries instead.
# Usage: scripts/vendor-wgpu-hal.sh <version>     e.g. scripts/vendor-wgpu-hal.sh 30.0.1
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"
version="${1:?usage: scripts/vendor-wgpu-hal.sh <version>}"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
curl -fsSL "https://static.crates.io/crates/wgpu-hal/wgpu-hal-$version.crate" -o "$tmp/crate.tar.gz"
tar -xzf "$tmp/crate.tar.gz" -C "$tmp"
rm -rf vendor/wgpu-hal
mv "$tmp/wgpu-hal-$version" vendor/wgpu-hal
git apply --directory=vendor/wgpu-hal vendor/wgpu-hal.patch
echo "vendor/wgpu-hal: wgpu-hal $version + vendor/wgpu-hal.patch"
