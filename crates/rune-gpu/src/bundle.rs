//! Backend-neutral recorded render bundles (`RenderBundleEncoder`, `RenderBundle`, and
//! `RenderPass::execute_bundles`).
//!
//! Commands are captured into tightly packed slices owning cloned backend handles (`Arc`-backed on
//! Metal, DX12, Vulkan, and Noop; `Rc`-backed on WebGPU) so bundles outlive dropped caller handles
//! and observe subsequent buffer writes or swaps when replayed across frames.
//!
//! Replaying via [`crate::RenderPass::execute_bundles`] forwards each recorded command in exact
//! order while resetting pipeline, bind-group, vertex, index, and immediate bindings around each
//! non-empty bundle (preserving dynamic pass state such as viewport, scissor rect, blend constant,
//! and stencil reference).

#![forbid(unsafe_code)]

use core::fmt;
use core::hash::{Hash, Hasher};
use core::marker::PhantomData;
use core::num::NonZeroU32;
use core::ops::Range;
use std::sync::Arc;

use crate::error_hub::ErrorHub;
use crate::types::{
    BufferAddress, DynamicOffset, Features, IMMEDIATE_DATA_ALIGNMENT, IndexFormat, Label, Limits,
    TextureFormat,
};

const MAX_COLOR_ATTACHMENTS: usize = 8;

/// Depth-stencil attachment configuration for a [`RenderBundleEncoderDescriptor`].
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RenderBundleDepthStencil {
    pub format: TextureFormat,
    pub depth_read_only: bool,
    pub stencil_read_only: bool,
}

/// Describes a [`RenderBundle`] passed to [`RenderBundleEncoder::finish`].
#[repr(C)]
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct RenderBundleDescriptor<'a> {
    pub label: Label<'a>,
}

/// Describes a [`RenderBundleEncoder`] passed to [`crate::Device::create_render_bundle_encoder`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct RenderBundleEncoderDescriptor<'a> {
    pub label: Label<'a>,
    pub color_formats: &'a [Option<TextureFormat>],
    pub depth_stencil: Option<RenderBundleDepthStencil>,
    pub sample_count: u32,
    pub multiview: Option<NonZeroU32>,
}

#[derive(Debug)]
struct OwnedSlice<B> {
    buffer: B,
    offset: BufferAddress,
    size: BufferAddress,
}

#[derive(Debug)]
enum BundleCmd<P, G, B> {
    SetPipeline(P),
    SetBindGroup(u32, Option<G>, Range<usize>),
    SetVertexBuffer(u32, OwnedSlice<B>),
    SetIndexBuffer(OwnedSlice<B>, IndexFormat),
    SetImmediates(u32, Range<usize>),
    Draw(Range<u32>, Range<u32>),
    DrawIndexed(Range<u32>, i32, Range<u32>),
    DrawIndirect(B, BufferAddress),
    DrawIndexedIndirect(B, BufferAddress),
    PushDebugGroup(Range<usize>),
    PopDebugGroup,
    InsertDebugMarker(Range<usize>),
}

#[derive(Debug)]
struct RecordedBundle<P, G, B> {
    commands: Box<[BundleCmd<P, G, B>]>,
    dynamic_offsets: Box<[DynamicOffset]>,
    immediates: Box<[u8]>,
    labels: Box<str>,
}

#[derive(Debug)]
enum BundleState<P, G, B> {
    Valid(RecordedBundle<P, G, B>),
    Invalid(String),
}

enum EncoderError {
    /// Already reported when [`crate::Device::create_render_bundle_encoder`] ran.
    Reported(String),
    /// First recording error; reported once when [`RenderBundleEncoder::finish`] runs.
    Pending(String),
}

struct Recorder<P, G, B> {
    label: Option<String>,
    error_hub: Option<Arc<ErrorHub>>,
    commands: Vec<BundleCmd<P, G, B>>,
    dynamic_offsets: Vec<DynamicOffset>,
    immediates: Vec<u8>,
    labels: String,
    has_pipeline: bool,
    has_index: bool,
    debug_group_depth: u32,
    error: Option<EncoderError>,
}

trait BundleTarget {
    type Pipeline;
    type BindGroup;
    type Buffer;

    fn set_pipeline(&mut self, pipeline: &Self::Pipeline);
    fn set_bind_group(&mut self, index: u32, group: Option<&Self::BindGroup>, offsets: &[u32]);
    fn set_vertex_buffer(&mut self, slot: u32, slice: &OwnedSlice<Self::Buffer>);
    fn set_index_buffer(&mut self, slice: &OwnedSlice<Self::Buffer>, format: IndexFormat);
    fn set_immediates(&mut self, offset: u32, data: &[u8]);
    fn draw(&mut self, vertices: Range<u32>, instances: Range<u32>);
    fn draw_indexed(&mut self, indices: Range<u32>, base_vertex: i32, instances: Range<u32>);
    fn draw_indirect(&mut self, buffer: &Self::Buffer, offset: BufferAddress);
    fn draw_indexed_indirect(&mut self, buffer: &Self::Buffer, offset: BufferAddress);
    fn push_debug_group(&mut self, label: &str);
    fn pop_debug_group(&mut self);
    fn insert_debug_marker(&mut self, label: &str);
    fn reset_bundle_state(&mut self);
    fn report_validation(&mut self, message: String);
}

fn validate_encoder_descriptor(
    desc: &RenderBundleEncoderDescriptor<'_>,
    features: Features,
    limits: &Limits,
) -> Result<(), String> {
    if desc.multiview.is_some() && !features.contains(Features::MULTIVIEW) {
        return Err("render bundle multiview requires Features::MULTIVIEW".into());
    }
    if !matches!(desc.sample_count, 1 | 2 | 4 | 8) {
        return Err(format!(
            "unsupported render bundle sample_count {} (expected 1, 2, 4, or 8)",
            desc.sample_count
        ));
    }
    let max_colors = usize::try_from(limits.max_color_attachments)
        .unwrap_or(MAX_COLOR_ATTACHMENTS)
        .min(MAX_COLOR_ATTACHMENTS);
    if desc.color_formats.len() > max_colors {
        return Err(format!(
            "render bundle has {} color attachments, exceeding device limit {max_colors}",
            desc.color_formats.len()
        ));
    }
    let mut have_attachment = false;
    for (index, slot) in desc.color_formats.iter().enumerate() {
        let Some(format) = *slot else { continue };
        have_attachment = true;
        if !format.has_color_aspect() {
            return Err(format!(
                "color attachment {index} format {format:?} is not a color format"
            ));
        }
    }
    if let Some(ds) = desc.depth_stencil {
        have_attachment = true;
        if !ds.format.has_depth_aspect() && !ds.format.has_stencil_aspect() {
            return Err(format!(
                "depth-stencil format {:?} has neither depth nor stencil aspect",
                ds.format
            ));
        }
    }
    if !have_attachment {
        return Err(
            "render bundle must specify at least one color or depth-stencil attachment".into(),
        );
    }
    Ok(())
}

impl<P, G, B> Recorder<P, G, B> {
    fn new(
        desc: &RenderBundleEncoderDescriptor<'_>,
        features: Features,
        limits: &Limits,
        error_hub: Option<Arc<ErrorHub>>,
    ) -> Self {
        let error = match validate_encoder_descriptor(desc, features, limits) {
            Ok(()) => None,
            Err(msg) => {
                let name = desc.label.unwrap_or("render bundle");
                let full = format!("{name}: {msg}");
                if let Some(hub) = &error_hub {
                    hub.report_validation(full.clone());
                }
                Some(EncoderError::Reported(full))
            }
        };
        Self {
            label: desc.label.map(str::to_owned),
            error_hub,
            commands: Vec::new(),
            dynamic_offsets: Vec::new(),
            immediates: Vec::new(),
            labels: String::new(),
            has_pipeline: false,
            has_index: false,
            debug_group_depth: 0,
            error,
        }
    }

    #[cold]
    #[inline(never)]
    fn fail(&mut self, message: impl Into<String>) {
        if self.error.is_none() {
            self.error = Some(EncoderError::Pending(message.into()));
        }
    }

    fn push_cmd(&mut self, cmd: BundleCmd<P, G, B>) {
        if self.error.is_none() {
            self.commands.push(cmd);
        }
    }

    fn push_label(&mut self, label: &str) -> Range<usize> {
        let start = self.labels.len();
        self.labels.push_str(label);
        start..self.labels.len()
    }

    fn check_draw(&mut self, call_name: &str, indexed: bool) -> bool {
        if self.error.is_some() {
            return false;
        }
        if !self.has_pipeline {
            self.fail(format!("{call_name}: no render pipeline bound"));
            return false;
        }
        if indexed && !self.has_index {
            self.fail(format!("{call_name}: no index buffer bound"));
            return false;
        }
        true
    }

    fn set_pipeline(&mut self, pipeline: P) {
        if self.error.is_none() {
            self.has_pipeline = true;
            self.commands.push(BundleCmd::SetPipeline(pipeline));
        }
    }

    fn set_bind_group(&mut self, index: u32, group: Option<G>, offsets: &[DynamicOffset]) {
        if self.error.is_none() {
            let start = self.dynamic_offsets.len();
            self.dynamic_offsets.extend_from_slice(offsets);
            let range = start..self.dynamic_offsets.len();
            self.commands
                .push(BundleCmd::SetBindGroup(index, group, range));
        }
    }

    fn set_vertex_buffer(&mut self, slot: u32, buffer: B, offset: u64, size: u64) {
        let slice = OwnedSlice {
            buffer,
            offset,
            size,
        };
        self.push_cmd(BundleCmd::SetVertexBuffer(slot, slice));
    }

    fn set_index_buffer(&mut self, buffer: B, offset: u64, size: u64, format: IndexFormat) {
        if self.error.is_none() {
            self.has_index = true;
            let slice = OwnedSlice {
                buffer,
                offset,
                size,
            };
            self.commands.push(BundleCmd::SetIndexBuffer(slice, format));
        }
    }

    fn set_immediates(&mut self, offset: u32, data: &[u8]) {
        if self.error.is_some() {
            return;
        }
        let Ok(len) = u32::try_from(data.len()) else {
            self.fail("RenderBundleEncoder::set_immediates: data length exceeds u32::MAX");
            return;
        };
        let align = IMMEDIATE_DATA_ALIGNMENT;
        if offset % align != 0 || len % align != 0 {
            self.fail(format!(
                "RenderBundleEncoder::set_immediates: offset ({offset}) and length ({len}) must be {align}-byte aligned"
            ));
            return;
        }
        if offset.checked_add(len).is_none() {
            self.fail(format!(
                "RenderBundleEncoder::set_immediates: range {offset}..+{len} overflows u32"
            ));
            return;
        }
        let start = self.immediates.len();
        self.immediates.extend_from_slice(data);
        let range = start..self.immediates.len();
        self.commands.push(BundleCmd::SetImmediates(offset, range));
    }

    fn draw(&mut self, vertices: Range<u32>, instances: Range<u32>) {
        if self.check_draw("RenderBundleEncoder::draw", false) {
            self.commands.push(BundleCmd::Draw(vertices, instances));
        }
    }

    fn draw_indexed(&mut self, indices: Range<u32>, base_vertex: i32, instances: Range<u32>) {
        if self.check_draw("RenderBundleEncoder::draw_indexed", true) {
            self.commands
                .push(BundleCmd::DrawIndexed(indices, base_vertex, instances));
        }
    }

    fn draw_indirect(&mut self, buffer: B, offset: BufferAddress) {
        if self.check_draw("RenderBundleEncoder::draw_indirect", false) {
            self.commands.push(BundleCmd::DrawIndirect(buffer, offset));
        }
    }

    fn draw_indexed_indirect(&mut self, buffer: B, offset: BufferAddress) {
        if self.check_draw("RenderBundleEncoder::draw_indexed_indirect", true) {
            self.commands
                .push(BundleCmd::DrawIndexedIndirect(buffer, offset));
        }
    }

    fn push_debug_group(&mut self, label: &str) {
        if self.error.is_some() {
            return;
        }
        let Some(next) = self.debug_group_depth.checked_add(1) else {
            self.fail("RenderBundleEncoder::push_debug_group: debug group nesting overflow");
            return;
        };
        self.debug_group_depth = next;
        let range = self.push_label(label);
        self.commands.push(BundleCmd::PushDebugGroup(range));
    }

    fn pop_debug_group(&mut self) {
        if self.error.is_some() {
            return;
        }
        let Some(next) = self.debug_group_depth.checked_sub(1) else {
            self.fail("RenderBundleEncoder::pop_debug_group: no active debug group");
            return;
        };
        self.debug_group_depth = next;
        self.commands.push(BundleCmd::PopDebugGroup);
    }

    fn insert_debug_marker(&mut self, label: &str) {
        if self.error.is_none() {
            let range = self.push_label(label);
            self.commands.push(BundleCmd::InsertDebugMarker(range));
        }
    }

    fn finish(mut self, desc: &RenderBundleDescriptor<'_>) -> BundleState<P, G, B> {
        if self.error.is_none() && self.debug_group_depth != 0 {
            self.error = Some(EncoderError::Pending(
                "render bundle ended with an unclosed debug group (missing pop_debug_group)".into(),
            ));
        }
        let name = desc
            .label
            .or(self.label.as_deref())
            .unwrap_or("render bundle");
        match self.error {
            Some(EncoderError::Reported(msg)) => BundleState::Invalid(msg),
            Some(EncoderError::Pending(msg)) => {
                let full = format!("{name}: {msg}");
                if let Some(hub) = &self.error_hub {
                    hub.report_validation(full.clone());
                }
                BundleState::Invalid(full)
            }
            None => BundleState::Valid(RecordedBundle {
                commands: self.commands.into_boxed_slice(),
                dynamic_offsets: self.dynamic_offsets.into_boxed_slice(),
                immediates: self.immediates.into_boxed_slice(),
                labels: self.labels.into_boxed_str(),
            }),
        }
    }
}

impl<P, G, B> RecordedBundle<P, G, B> {
    fn replay<T>(&self, target: &mut T)
    where
        T: BundleTarget<Pipeline = P, BindGroup = G, Buffer = B>,
    {
        for cmd in &self.commands {
            match cmd {
                BundleCmd::SetPipeline(p) => target.set_pipeline(p),
                BundleCmd::SetBindGroup(i, g, r) => {
                    target.set_bind_group(
                        *i,
                        g.as_ref(),
                        self.dynamic_offsets.get(r.clone()).unwrap_or(&[]),
                    );
                }
                BundleCmd::SetVertexBuffer(slot, s) => target.set_vertex_buffer(*slot, s),
                BundleCmd::SetIndexBuffer(s, fmt) => target.set_index_buffer(s, *fmt),
                BundleCmd::SetImmediates(off, r) => {
                    target.set_immediates(*off, self.immediates.get(r.clone()).unwrap_or(&[]));
                }
                BundleCmd::Draw(v, i) => target.draw(v.clone(), i.clone()),
                BundleCmd::DrawIndexed(idx, base, i) => {
                    target.draw_indexed(idx.clone(), *base, i.clone());
                }
                BundleCmd::DrawIndirect(b, off) => target.draw_indirect(b, *off),
                BundleCmd::DrawIndexedIndirect(b, off) => target.draw_indexed_indirect(b, *off),
                BundleCmd::PushDebugGroup(r) => {
                    if let Some(label) = self.labels.get(r.clone()) {
                        target.push_debug_group(label);
                    }
                }
                BundleCmd::PopDebugGroup => target.pop_debug_group(),
                BundleCmd::InsertDebugMarker(r) => {
                    if let Some(label) = self.labels.get(r.clone()) {
                        target.insert_debug_marker(label);
                    }
                }
            }
        }
    }
}

fn replay_bundles<'a, T, I>(target: &mut T, bundles: I)
where
    T: BundleTarget,
    I: IntoIterator<Item = &'a BundleState<T::Pipeline, T::BindGroup, T::Buffer>>,
    T::Pipeline: 'a,
    T::BindGroup: 'a,
    T::Buffer: 'a,
{
    let mut started = false;
    for bundle in bundles {
        if !started {
            target.reset_bundle_state();
            started = true;
        }
        match bundle {
            BundleState::Invalid(reason) => target.report_validation(format!(
                "RenderPass::execute_bundles: invalid render bundle ({reason})"
            )),
            BundleState::Valid(recorded) if !recorded.commands.is_empty() => {
                recorded.replay(target);
                target.reset_bundle_state();
            }
            BundleState::Valid(_) => {}
        }
    }
}

/// Pre-recorded reusable bundle of render draw commands.
///
/// Created by [`RenderBundleEncoder::finish`] and executed via
/// [`crate::RenderPass::execute_bundles`]. Cloning is O(1) and shares the recorded command list.
#[derive(Clone, Debug)]
pub struct RenderBundle(Arc<BundleState<crate::RenderPipeline, crate::BindGroup, crate::Buffer>>);

impl PartialEq for RenderBundle {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for RenderBundle {}

impl Hash for RenderBundle {
    fn hash<H: Hasher>(&self, state: &mut H) {
        core::ptr::hash(Arc::as_ptr(&self.0), state);
    }
}

/// Records a reusable sequence of render draw commands into a [`RenderBundle`].
///
/// Created by [`crate::Device::create_render_bundle_encoder`].
pub struct RenderBundleEncoder<'a> {
    inner: Recorder<crate::RenderPipeline, crate::BindGroup, crate::Buffer>,
    _marker: PhantomData<(*const u8, &'a ())>,
}

impl fmt::Debug for RenderBundleEncoder<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RenderBundleEncoder")
            .field("label", &self.inner.label)
            .field("commands", &self.inner.commands.len())
            .field("valid", &self.inner.error.is_none())
            .finish()
    }
}

macro_rules! match_backend {
    (metal => $m:expr, dx12 => $d:expr, vulkan => $v:expr, webgpu => $w:expr, noop => $n:expr $(,)?) => {{
        #[cfg(all(
            target_vendor = "apple",
            feature = "metal-backend",
            not(feature = "test-gpu-noop")
        ))]
        {
            $m
        }
        #[cfg(all(target_os = "windows", not(feature = "test-gpu-noop")))]
        {
            $d
        }
        #[cfg(all(
            any(target_os = "linux", target_os = "android"),
            not(feature = "test-gpu-noop")
        ))]
        {
            $v
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        {
            $w
        }
        #[cfg(all(
            not(all(target_arch = "wasm32", target_os = "unknown")),
            any(
                feature = "test-gpu-noop",
                all(target_vendor = "apple", not(feature = "metal-backend")),
                not(any(
                    target_vendor = "apple",
                    target_os = "windows",
                    target_os = "linux",
                    target_os = "android",
                )),
            ),
        ))]
        {
            $n
        }
    }};
}

#[inline]
fn slice_byte_len(slice: &crate::BufferSlice<'_>) -> BufferAddress {
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        slice.byte_len()
    }
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        slice.size()
    }
}

fn device_error_hub(device: &crate::Device) -> Option<Arc<ErrorHub>> {
    let _ = device;
    match_backend!(
        metal => Some(device.error_hub()),
        dx12 => Some(Arc::clone(&device.0.error_hub)),
        vulkan => Some(Arc::clone(&device.0.shared.error_hub)),
        webgpu => None,
        noop => Some(Arc::clone(&device.inner.hub)),
    )
}

impl BundleTarget for crate::RenderPass<'_> {
    type Pipeline = crate::RenderPipeline;
    type BindGroup = crate::BindGroup;
    type Buffer = crate::Buffer;

    fn set_pipeline(&mut self, p: &Self::Pipeline) {
        crate::RenderPass::set_pipeline(self, p);
    }
    fn set_bind_group(&mut self, i: u32, g: Option<&Self::BindGroup>, o: &[DynamicOffset]) {
        crate::RenderPass::set_bind_group(self, i, g, o);
    }
    fn set_vertex_buffer(&mut self, slot: u32, s: &OwnedSlice<Self::Buffer>) {
        crate::RenderPass::set_vertex_buffer(
            self,
            slot,
            s.buffer.slice(s.offset..s.offset.saturating_add(s.size)),
        );
    }
    fn set_index_buffer(&mut self, s: &OwnedSlice<Self::Buffer>, fmt: IndexFormat) {
        crate::RenderPass::set_index_buffer(
            self,
            s.buffer.slice(s.offset..s.offset.saturating_add(s.size)),
            fmt,
        );
    }
    fn set_immediates(&mut self, offset: u32, data: &[u8]) {
        crate::RenderPass::set_immediates(self, offset, data);
    }
    fn draw(&mut self, vertices: Range<u32>, instances: Range<u32>) {
        crate::RenderPass::draw(self, vertices, instances);
    }
    fn draw_indexed(&mut self, indices: Range<u32>, base_vertex: i32, instances: Range<u32>) {
        crate::RenderPass::draw_indexed(self, indices, base_vertex, instances);
    }
    fn draw_indirect(&mut self, buffer: &Self::Buffer, offset: BufferAddress) {
        crate::RenderPass::draw_indirect(self, buffer, offset);
    }
    fn draw_indexed_indirect(&mut self, buffer: &Self::Buffer, offset: BufferAddress) {
        crate::RenderPass::draw_indexed_indirect(self, buffer, offset);
    }
    fn push_debug_group(&mut self, label: &str) {
        crate::RenderPass::push_debug_group(self, label);
    }
    fn pop_debug_group(&mut self) {
        crate::RenderPass::pop_debug_group(self);
    }
    fn insert_debug_marker(&mut self, label: &str) {
        crate::RenderPass::insert_debug_marker(self, label);
    }
    fn reset_bundle_state(&mut self) {
        let _ = &self;
        match_backend!(
            metal => crate::RenderPass::reset_bundle_state(self),
            dx12 => crate::RenderPass::reset_bundle_state(self),
            vulkan => crate::RenderPass::reset_bundle_state(self),
            webgpu => (),
            noop => (),
        );
    }
    fn report_validation(&mut self, message: String) {
        let _ = (&self, &message);
        match_backend!(
            metal => crate::RenderPass::report_bundle_error(self, message),
            dx12 => crate::RenderPass::report_bundle_error(self, message),
            vulkan => crate::RenderPass::report_bundle_error(self, message),
            webgpu => (),
            noop => (),
        );
    }
}

impl RenderBundleEncoder<'_> {
    /// Sets the active render pipeline for subsequent draw commands in this bundle.
    pub fn set_pipeline(&mut self, pipeline: &crate::RenderPipeline) {
        self.inner.set_pipeline(pipeline.clone());
    }
    /// Sets the active bind group (or clears it with `None`) at `index`.
    pub fn set_bind_group<'b>(
        &mut self,
        index: u32,
        bind_group: impl Into<Option<&'b crate::BindGroup>>,
        offsets: &[DynamicOffset],
    ) {
        self.inner
            .set_bind_group(index, bind_group.into().cloned(), offsets);
    }
    /// Assigns a vertex buffer slice to `slot`.
    pub fn set_vertex_buffer(&mut self, slot: u32, buffer_slice: crate::BufferSlice<'_>) {
        let size = slice_byte_len(&buffer_slice);
        self.inner.set_vertex_buffer(
            slot,
            buffer_slice.buffer().clone(),
            buffer_slice.offset(),
            size,
        );
    }
    /// Sets the active index buffer slice and index element format.
    pub fn set_index_buffer(
        &mut self,
        buffer_slice: crate::BufferSlice<'_>,
        index_format: IndexFormat,
    ) {
        let size = slice_byte_len(&buffer_slice);
        self.inner.set_index_buffer(
            buffer_slice.buffer().clone(),
            buffer_slice.offset(),
            size,
            index_format,
        );
    }
    /// Writes 4-byte-aligned immediate data at `offset` for subsequent draws in this bundle.
    pub fn set_immediates(&mut self, offset: u32, data: &[u8]) {
        self.inner.set_immediates(offset, data);
    }
    /// Records a non-indexed draw call.
    pub fn draw(&mut self, vertices: Range<u32>, instances: Range<u32>) {
        self.inner.draw(vertices, instances);
    }
    /// Records an indexed draw call.
    pub fn draw_indexed(&mut self, indices: Range<u32>, base_vertex: i32, instances: Range<u32>) {
        self.inner.draw_indexed(indices, base_vertex, instances);
    }
    /// Records an indirect non-indexed draw call.
    pub fn draw_indirect(&mut self, indirect_buffer: &crate::Buffer, offset: BufferAddress) {
        self.inner.draw_indirect(indirect_buffer.clone(), offset);
    }
    /// Records an indirect indexed draw call.
    pub fn draw_indexed_indirect(
        &mut self,
        indirect_buffer: &crate::Buffer,
        offset: BufferAddress,
    ) {
        self.inner
            .draw_indexed_indirect(indirect_buffer.clone(), offset);
    }
    /// Starts a debug group inside this bundle.
    pub fn push_debug_group(&mut self, label: &str) {
        self.inner.push_debug_group(label);
    }
    /// Ends the most recent debug group inside this bundle.
    pub fn pop_debug_group(&mut self) {
        self.inner.pop_debug_group();
    }
    /// Inserts a single debug marker inside this bundle.
    pub fn insert_debug_marker(&mut self, label: &str) {
        self.inner.insert_debug_marker(label);
    }
    /// Finishes recording and returns an immutable, reusable [`RenderBundle`].
    #[must_use]
    pub fn finish(self, desc: &RenderBundleDescriptor<'_>) -> RenderBundle {
        RenderBundle(Arc::new(self.inner.finish(desc)))
    }
}

impl crate::Device {
    /// Creates a [`RenderBundleEncoder`] for recording reusable draw commands.
    #[must_use]
    pub fn create_render_bundle_encoder<'a>(
        &self,
        desc: &RenderBundleEncoderDescriptor<'_>,
    ) -> RenderBundleEncoder<'a> {
        let hub = device_error_hub(self);
        RenderBundleEncoder {
            inner: Recorder::new(desc, self.features(), &self.limits(), hub),
            _marker: PhantomData,
        }
    }
}

impl crate::RenderPass<'_> {
    /// Replays `render_bundles` into this pass in exact iterator order, resetting pipeline,
    /// bind-group, vertex, index, and immediate state around each non-empty bundle.
    pub fn execute_bundles<'a, I>(&mut self, render_bundles: I)
    where
        I: IntoIterator<Item = &'a RenderBundle>,
    {
        replay_bundles(
            self,
            render_bundles.into_iter().map(|bundle| bundle.0.as_ref()),
        );
    }
}

#[cfg(test)]
#[path = "bundle_tests.rs"]
mod tests;
