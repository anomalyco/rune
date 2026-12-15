//! Ray-tracing acceleration structure (BLAS/TLAS) descriptors matching `wgpu-types` 30.0.1.

use core::fmt;

use super::{
    AccelerationStructureFlags, AccelerationStructureGeometryFlags, BufferAddress, IndexFormat,
    Label, VertexFormat,
};

pub const AABB_GEOMETRY_MIN_STRIDE: BufferAddress = 24;
pub const TRANSFORM_BUFFER_ALIGNMENT: BufferAddress = 16;
pub const INSTANCE_BUFFER_ALIGNMENT: BufferAddress = 16;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlasTriangleGeometrySizeDescriptor {
    pub vertex_format: VertexFormat,
    pub vertex_count: u32,
    pub index_format: Option<IndexFormat>,
    pub index_count: Option<u32>,
    pub flags: AccelerationStructureGeometryFlags,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlasAABBGeometrySizeDescriptor {
    pub primitive_count: u32,
    pub flags: AccelerationStructureGeometryFlags,
}

#[derive(Clone, Debug)]
pub enum BlasGeometrySizeDescriptors {
    Triangles {
        descriptors: Vec<BlasTriangleGeometrySizeDescriptor>,
    },
    AABBs {
        descriptors: Vec<BlasAABBGeometrySizeDescriptor>,
    },
}

#[repr(u8)]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum AccelerationStructureUpdateMode {
    Build,
    PreferUpdate,
}

#[repr(C)]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CreateBlasDescriptor<L = Label<'static>> {
    pub label: L,
    pub flags: AccelerationStructureFlags,
    pub update_mode: AccelerationStructureUpdateMode,
}

impl<L> CreateBlasDescriptor<L> {
    pub fn map_label<'a, K>(&'a self, fun: impl FnOnce(&'a L) -> K) -> CreateBlasDescriptor<K> {
        CreateBlasDescriptor {
            label: fun(&self.label),
            flags: self.flags,
            update_mode: self.update_mode,
        }
    }
}

#[repr(C)]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CreateTlasDescriptor<L = Label<'static>> {
    pub label: L,
    pub max_instances: u32,
    pub flags: AccelerationStructureFlags,
    pub update_mode: AccelerationStructureUpdateMode,
}

impl<L> CreateTlasDescriptor<L> {
    pub fn map_label<'a, K>(&'a self, fun: impl FnOnce(&'a L) -> K) -> CreateTlasDescriptor<K> {
        CreateTlasDescriptor {
            label: fun(&self.label),
            flags: self.flags,
            update_mode: self.update_mode,
            max_instances: self.max_instances,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AccelerationStructureCopy {
    Clone,
    Compact,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AccelerationStructureType {
    Triangles,
    AABBs,
    Instances,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct BlasAsyncError;

impl fmt::Display for BlasAsyncError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("failed to compact BLAS")
    }
}

impl core::error::Error for BlasAsyncError {}
