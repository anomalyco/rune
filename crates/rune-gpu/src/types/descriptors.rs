//! Device, buffer, query, command, shader, and error descriptors matching
//! `wgpu` / `wgpu-types` 30.0.1.

use core::fmt;
use core::marker::PhantomData;
use std::borrow::Cow;

use super::{
    BufferAddress, BufferUsages, BufferUses, ExperimentalFeatures, Features, Label, Limits,
    MemoryHints, PipelineStatisticsTypes, Trace,
};

#[derive(Clone, Debug, Default)]
pub struct DeviceDescriptor<L = Label<'static>> {
    pub label: L,
    pub required_features: Features,
    pub required_limits: Limits,
    pub experimental_features: ExperimentalFeatures,
    pub memory_hints: MemoryHints,
    pub trace: Trace,
}

impl<L> DeviceDescriptor<L> {
    #[must_use]
    pub fn map_label<'a, K>(&'a self, fun: impl FnOnce(&'a L) -> K) -> DeviceDescriptor<K> {
        DeviceDescriptor {
            label: fun(&self.label),
            required_features: self.required_features,
            required_limits: self.required_limits.clone(),
            experimental_features: self.experimental_features,
            memory_hints: self.memory_hints.clone(),
            trace: self.trace.clone(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct RequestDeviceError {
    message: String,
}

impl RequestDeviceError {
    pub fn from_message(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for RequestDeviceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl core::error::Error for RequestDeviceError {}

#[repr(u8)]
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum DeviceLostReason {
    Unknown = 0,
    Destroyed = 1,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, PartialOrd)]
pub enum ErrorFilter {
    OutOfMemory,
    Validation,
    Internal,
}

#[cfg(not(target_arch = "wasm32"))]
pub type ErrorSource = Box<dyn core::error::Error + Send + Sync + 'static>;
#[cfg(target_arch = "wasm32")]
pub type ErrorSource = Box<dyn core::error::Error + 'static>;

#[derive(Debug)]
pub enum Error {
    OutOfMemory {
        source: ErrorSource,
    },
    Validation {
        source: ErrorSource,
        description: String,
    },
    Internal {
        source: ErrorSource,
        description: String,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OutOfMemory { source } => write!(f, "Out of memory: {source}"),
            Self::Validation { description, .. } => write!(f, "Validation Error: {description}"),
            Self::Internal { description, .. } => write!(f, "Internal Error: {description}"),
        }
    }
}

impl core::error::Error for Error {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match self {
            Self::OutOfMemory { source }
            | Self::Validation { source, .. }
            | Self::Internal { source, .. } => Some(&**source),
        }
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum MapMode {
    Read,
    Write,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct BufferAsyncError;

impl fmt::Display for BufferAsyncError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Error occurred")
    }
}

impl core::error::Error for BufferAsyncError {}

#[derive(Clone, Debug)]
pub struct MapRangeError(pub String);

impl fmt::Display for MapRangeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl core::error::Error for MapRangeError {}

#[repr(C)]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct BufferDescriptor<L = Label<'static>> {
    pub label: L,
    pub size: BufferAddress,
    pub usage: BufferUsages,
    pub mapped_at_creation: bool,
}

impl<L> BufferDescriptor<L> {
    #[must_use]
    pub fn map_label<'a, K>(&'a self, fun: impl FnOnce(&'a L) -> K) -> BufferDescriptor<K> {
        BufferDescriptor {
            label: fun(&self.label),
            size: self.size,
            usage: self.usage,
            mapped_at_creation: self.mapped_at_creation,
        }
    }
}

#[derive(Clone, Debug)]
pub struct BufferTransition<T> {
    pub buffer: T,
    pub state: BufferUses,
}

#[repr(C)]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CommandEncoderDescriptor<L = Label<'static>> {
    pub label: L,
}

impl<L> CommandEncoderDescriptor<L> {
    #[must_use]
    pub fn map_label<'a, K>(&'a self, fun: impl FnOnce(&'a L) -> K) -> CommandEncoderDescriptor<K> {
        CommandEncoderDescriptor {
            label: fun(&self.label),
        }
    }
}

impl<T> Default for CommandEncoderDescriptor<Option<T>> {
    fn default() -> Self {
        Self { label: None }
    }
}

#[repr(C)]
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct CommandBufferDescriptor<L = Label<'static>> {
    pub label: L,
}

impl<L> CommandBufferDescriptor<L> {
    #[must_use]
    pub fn map_label<'a, K>(&'a self, fun: impl FnOnce(&'a L) -> K) -> CommandBufferDescriptor<K> {
        CommandBufferDescriptor {
            label: fun(&self.label),
        }
    }
}

#[derive(Clone, Debug)]
pub struct QuerySetDescriptor<L = Label<'static>> {
    pub label: L,
    pub ty: QueryType,
    pub count: u32,
}

impl<L> QuerySetDescriptor<L> {
    #[must_use]
    pub fn map_label<'a, K>(&'a self, fun: impl FnOnce(&'a L) -> K) -> QuerySetDescriptor<K> {
        QuerySetDescriptor {
            label: fun(&self.label),
            ty: self.ty,
            count: self.count,
        }
    }
}

#[derive(Copy, Clone, Debug)]
pub enum QueryType {
    Occlusion,
    Timestamp,
    PipelineStatistics(PipelineStatisticsTypes),
}

#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum ShaderSource<'a> {
    Wgsl(Cow<'a, str>),
    Dummy(PhantomData<&'a ()>),
}

#[derive(Clone, Debug)]
pub struct ShaderModuleDescriptor<'a> {
    pub label: Label<'a>,
    pub source: ShaderSource<'a>,
}

#[derive(Debug, Clone)]
pub struct PassthroughShaderEntryPoint<'a> {
    pub name: Cow<'a, str>,
    pub workgroup_size: (u32, u32, u32),
}

#[derive(Debug, Clone)]
pub struct CreateShaderModuleDescriptorPassthrough<'a, L> {
    pub label: L,
    pub entry_points: Cow<'a, [PassthroughShaderEntryPoint<'a>]>,
    pub spirv: Option<Cow<'a, [u32]>>,
    pub dxil: Option<Cow<'a, [u8]>>,
    pub hlsl: Option<Cow<'a, str>>,
    pub metallib: Option<Cow<'a, [u8]>>,
    pub msl: Option<Cow<'a, str>>,
    pub glsl: Option<Cow<'a, str>>,
    pub wgsl: Option<Cow<'a, str>>,
}

impl<'a, L> CreateShaderModuleDescriptorPassthrough<'a, L> {
    #[must_use]
    pub fn map_label<K>(
        &self,
        fun: impl FnOnce(&L) -> K,
    ) -> CreateShaderModuleDescriptorPassthrough<'a, K> {
        CreateShaderModuleDescriptorPassthrough {
            label: fun(&self.label),
            entry_points: self.entry_points.clone(),
            spirv: self.spirv.clone(),
            dxil: self.dxil.clone(),
            hlsl: self.hlsl.clone(),
            metallib: self.metallib.clone(),
            msl: self.msl.clone(),
            glsl: self.glsl.clone(),
            wgsl: self.wgsl.clone(),
        }
    }
}

impl<L: Default> Default for CreateShaderModuleDescriptorPassthrough<'_, L> {
    fn default() -> Self {
        Self {
            label: Default::default(),
            entry_points: Cow::Borrowed(&[]),
            spirv: None,
            dxil: None,
            metallib: None,
            msl: None,
            hlsl: None,
            glsl: None,
            wgsl: None,
        }
    }
}

pub type ShaderModuleDescriptorPassthrough<'a> =
    CreateShaderModuleDescriptorPassthrough<'a, Label<'a>>;

#[derive(Debug, Clone)]
pub struct CompilationInfo {
    pub messages: Vec<CompilationMessage>,
}

#[derive(Debug, Clone)]
pub struct CompilationMessage {
    pub message: String,
    pub message_type: CompilationMessageType,
    pub location: Option<SourceLocation>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompilationMessageType {
    Error,
    Warning,
    Info,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct SourceLocation {
    pub line_number: u32,
    pub line_position: u32,
    pub offset: u32,
    pub length: u32,
}
