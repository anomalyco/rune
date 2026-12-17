//! Direct3D 12 resource, heap, barrier, and copy `#[repr(C)]` ABI structs.

#![allow(unsafe_code, non_snake_case, non_camel_case_types)]

use core::mem::ManuallyDrop;

use super::consts::*;
use super::ID3D12Resource;
use crate::win_com::dxgi::{DXGI_FORMAT, DXGI_SAMPLE_DESC};

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct D3D12_BOX {
    pub left: u32,
    pub top: u32,
    pub front: u32,
    pub right: u32,
    pub bottom: u32,
    pub back: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct D3D12_RANGE {
    pub Begin: usize,
    pub End: usize,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct D3D12_VIEWPORT {
    pub TopLeftX: f32,
    pub TopLeftY: f32,
    pub Width: f32,
    pub Height: f32,
    pub MinDepth: f32,
    pub MaxDepth: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct D3D12_CPU_DESCRIPTOR_HANDLE {
    pub ptr: usize,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct D3D12_GPU_DESCRIPTOR_HANDLE {
    pub ptr: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct D3D12_HEAP_PROPERTIES {
    pub Type: D3D12_HEAP_TYPE,
    pub CPUPageProperty: D3D12_CPU_PAGE_PROPERTY,
    pub MemoryPoolPreference: D3D12_MEMORY_POOL,
    pub CreationNodeMask: u32,
    pub VisibleNodeMask: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct D3D12_HEAP_DESC {
    pub SizeInBytes: u64,
    pub Properties: D3D12_HEAP_PROPERTIES,
    pub Alignment: u64,
    pub Flags: D3D12_HEAP_FLAGS,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct D3D12_RESOURCE_DESC {
    pub Dimension: D3D12_RESOURCE_DIMENSION,
    pub Alignment: u64,
    pub Width: u64,
    pub Height: u32,
    pub DepthOrArraySize: u16,
    pub MipLevels: u16,
    pub Format: DXGI_FORMAT,
    pub SampleDesc: DXGI_SAMPLE_DESC,
    pub Layout: D3D12_TEXTURE_LAYOUT,
    pub Flags: D3D12_RESOURCE_FLAGS,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct D3D12_RESOURCE_ALLOCATION_INFO {
    pub SizeInBytes: u64,
    pub Alignment: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct D3D12_DEPTH_STENCIL_VALUE {
    pub Depth: f32,
    pub Stencil: u8,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union D3D12_CLEAR_VALUE_0 {
    pub Color: [f32; 4],
    pub DepthStencil: D3D12_DEPTH_STENCIL_VALUE,
}
impl Default for D3D12_CLEAR_VALUE_0 {
    fn default() -> Self { unsafe { core::mem::zeroed() } }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct D3D12_CLEAR_VALUE {
    pub Format: DXGI_FORMAT,
    pub Anonymous: D3D12_CLEAR_VALUE_0,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct D3D12_COMMAND_QUEUE_DESC {
    pub Type: D3D12_COMMAND_LIST_TYPE,
    pub Priority: i32,
    pub Flags: D3D12_COMMAND_QUEUE_FLAGS,
    pub NodeMask: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct D3D12_DESCRIPTOR_HEAP_DESC {
    pub Type: D3D12_DESCRIPTOR_HEAP_TYPE,
    pub NumDescriptors: u32,
    pub Flags: D3D12_DESCRIPTOR_HEAP_FLAGS,
    pub NodeMask: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct D3D12_QUERY_HEAP_DESC {
    pub Type: D3D12_QUERY_HEAP_TYPE,
    pub Count: u32,
    pub NodeMask: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct D3D12_SUBRESOURCE_FOOTPRINT {
    pub Format: DXGI_FORMAT,
    pub Width: u32,
    pub Height: u32,
    pub Depth: u32,
    pub RowPitch: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
    pub Offset: u64,
    pub Footprint: D3D12_SUBRESOURCE_FOOTPRINT,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union D3D12_TEXTURE_COPY_LOCATION_0 {
    pub PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    pub SubresourceIndex: u32,
}
impl Default for D3D12_TEXTURE_COPY_LOCATION_0 {
    fn default() -> Self { unsafe { core::mem::zeroed() } }
}

#[repr(C)]
pub struct D3D12_TEXTURE_COPY_LOCATION {
    pub pResource: ManuallyDrop<Option<ID3D12Resource>>,
    pub Type: D3D12_TEXTURE_COPY_TYPE,
    pub Anonymous: D3D12_TEXTURE_COPY_LOCATION_0,
}
impl Default for D3D12_TEXTURE_COPY_LOCATION {
    fn default() -> Self {
        Self { pResource: ManuallyDrop::new(None), Type: Default::default(), Anonymous: Default::default() }
    }
}

#[repr(C)]
pub struct D3D12_RESOURCE_TRANSITION_BARRIER {
    pub pResource: ManuallyDrop<Option<ID3D12Resource>>,
    pub Subresource: u32,
    pub StateBefore: D3D12_RESOURCE_STATES,
    pub StateAfter: D3D12_RESOURCE_STATES,
}
impl Default for D3D12_RESOURCE_TRANSITION_BARRIER {
    fn default() -> Self {
        Self { pResource: ManuallyDrop::new(None), Subresource: Default::default(), StateBefore: Default::default(), StateAfter: Default::default() }
    }
}

#[repr(C)]
pub struct D3D12_RESOURCE_ALIASING_BARRIER {
    pub pResourceBefore: ManuallyDrop<Option<ID3D12Resource>>,
    pub pResourceAfter: ManuallyDrop<Option<ID3D12Resource>>,
}
impl Default for D3D12_RESOURCE_ALIASING_BARRIER {
    fn default() -> Self {
        Self { pResourceBefore: ManuallyDrop::new(None), pResourceAfter: ManuallyDrop::new(None) }
    }
}

#[repr(C)]
pub struct D3D12_RESOURCE_UAV_BARRIER {
    pub pResource: ManuallyDrop<Option<ID3D12Resource>>,
}
impl Default for D3D12_RESOURCE_UAV_BARRIER {
    fn default() -> Self {
        Self { pResource: ManuallyDrop::new(None) }
    }
}

#[repr(C)]
pub union D3D12_RESOURCE_BARRIER_0 {
    pub Transition: ManuallyDrop<D3D12_RESOURCE_TRANSITION_BARRIER>,
    pub Aliasing: ManuallyDrop<D3D12_RESOURCE_ALIASING_BARRIER>,
    pub UAV: ManuallyDrop<D3D12_RESOURCE_UAV_BARRIER>,
}
impl Default for D3D12_RESOURCE_BARRIER_0 {
    fn default() -> Self { Self { UAV: ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER::default()) } }
}

#[repr(C)]
#[derive(Default)]
pub struct D3D12_RESOURCE_BARRIER {
    pub Type: D3D12_RESOURCE_BARRIER_TYPE,
    pub Flags: D3D12_RESOURCE_BARRIER_FLAGS,
    pub Anonymous: D3D12_RESOURCE_BARRIER_0,
}
