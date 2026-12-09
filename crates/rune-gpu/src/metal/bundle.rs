//! Recorded and replayed render bundles (`wgpu::RenderBundleEncoder`, `wgpu::RenderBundle`, and
//! `RenderPass::execute_bundles`).
//!
//! Commands are recorded into flat, tightly packed slices holding `Arc` references to pipelines,
//! bind groups, and buffer `Store`s so bundles outlive dropped user handles and observe subsequent
//! buffer writes/swaps when replayed across frames. Replay enforces WebGPU compatibility and state
//! isolation between the pass and each bundle while preserving dynamic pass state (viewport,
//! scissor rect, blend constant, stencil reference).

#![forbid(unsafe_code)]

use std::ops::Range;
use std::sync::Arc;

use wgpu::custom::*;

use crate::bundle_check::{
    PassContext, check_bundle_compatible, check_pipeline_compatible, validate_bundle_descriptor,
    validate_immediates, validate_index_buffer, validate_indexed_draw_range,
    validate_vertex_buffer,
};
use crate::indirect::{IndirectDrawKind, validate_draw};
use super::layout::{BindGroup, GroupRaw};
use super::pass::{GROUPS, MetalPass, VERTEX_SLOTS};
use super::pipeline::{PipelineRaw, RenderPipeline};
use super::resource::MetalBuffer;
use super::store::Store;
use super::Shared;

#[derive(Debug)]
enum BundleCmd {
    SetPipeline(Arc<PipelineRaw>),
    SetBindGroup {
        index: u32,
        group: Option<Arc<GroupRaw>>,
        offsets: Range<usize>,
    },
    SetIndexBuffer {
        store: Arc<Store>,
        format: wgpu::IndexFormat,
        offset: wgpu::BufferAddress,
    },
    SetVertexBuffer {
        slot: u32,
        store: Option<Arc<Store>>,
        offset: wgpu::BufferAddress,
    },
    SetImmediates {
        offset: u32,
        data: Range<usize>,
    },
    Draw {
        vertices: Range<u32>,
        instances: Range<u32>,
    },
    DrawIndexed {
        indices: Range<u32>,
        base_vertex: i32,
        instances: Range<u32>,
    },
    DrawIndirect {
        kind: IndirectDrawKind,
        store: Arc<Store>,
        usage: wgpu::BufferUsages,
        device_id: usize,
        offset: wgpu::BufferAddress,
    },
}

#[derive(Debug)]
enum EncoderError {
    /// Already reported in `Device::create_render_bundle_encoder`; do not report again in `finish`.
    Reported(String),
    /// First recording error; reported once in `RenderBundleEncoder::finish`.
    Pending(String),
}

#[derive(Debug)]
pub(crate) struct MetalRenderBundleEncoder {
    shared: Arc<Shared>,
    label: Option<String>,
    context: PassContext,
    commands: Vec<BundleCmd>,
    dynamic_offsets: Vec<u32>,
    immediates: Vec<u8>,
    pipeline: Option<Arc<PipelineRaw>>,
    pipeline_oom: bool,
    index_bound: bool,
    index_oom: bool,
    index_limit: u64,
    error: Option<EncoderError>,
}

#[derive(Debug)]
struct RecordedBundle {
    context: PassContext,
    commands: Box<[BundleCmd]>,
    dynamic_offsets: Box<[u32]>,
    immediates: Box<[u8]>,
}

#[derive(Debug)]
enum BundleState {
    Valid(RecordedBundle),
    Invalid(String),
}

#[derive(Debug)]
pub(crate) struct MetalRenderBundle {
    device_id: usize,
    state: BundleState,
}

impl RenderBundleInterface for MetalRenderBundle {}

impl MetalRenderBundleEncoder {
    pub(super) fn create(
        shared: &Arc<Shared>,
        desc: &wgpu::RenderBundleEncoderDescriptor<'_>,
    ) -> Self {
        let label = desc.label.map(str::to_owned);
        let name = desc.label.unwrap_or("render bundle encoder");
        let (context, error) = match validate_bundle_descriptor(
            desc,
            shared.max_color_attachments,
            shared.max_color_attachment_bytes_per_sample,
            shared.device_features,
            shared.sample_counts,
        ) {
            Ok(context) => (context, None),
            Err(msg) => {
                let full = format!("{name}: {msg}");
                shared.report(wgpu::ErrorFilter::Validation, full.clone());
                (PassContext::default(), Some(EncoderError::Reported(full)))
            }
        };
        Self {
            shared: Arc::clone(shared),
            label,
            context,
            commands: Vec::new(),
            dynamic_offsets: Vec::new(),
            immediates: Vec::new(),
            pipeline: None,
            pipeline_oom: false,
            index_bound: false,
            index_oom: false,
            index_limit: 0,
            error,
        }
    }

    fn fail(&mut self, msg: impl Into<String>) {
        if self.error.is_none() {
            self.error = Some(EncoderError::Pending(msg.into()));
        }
    }

    fn record_indirect(
        &mut self,
        call_name: &str,
        kind: IndirectDrawKind,
        indirect_buffer: &DispatchBuffer,
        indirect_offset: wgpu::BufferAddress,
    ) {
        if self.error.is_some() || self.pipeline_oom {
            return;
        }
        if self.pipeline.is_none() {
            self.fail(format!("{call_name}: no render pipeline bound"));
            return;
        }
        if kind == IndirectDrawKind::DrawIndexed {
            if self.index_oom {
                return;
            }
            if !self.index_bound {
                self.fail(format!("{call_name}: no index buffer bound"));
                return;
            }
        }
        if !self.shared.supports_indirect {
            self.fail(format!(
                "{call_name}: Metal device does not support indirect draw execution"
            ));
            return;
        }
        let Some(mb) = indirect_buffer.as_custom::<MetalBuffer>() else {
            self.fail(format!(
                "{call_name}: indirect buffer does not belong to Rune's Metal backend"
            ));
            return;
        };
        if mb.shared.device_id() != self.shared.device_id() {
            self.fail(format!(
                "{call_name}: indirect buffer belongs to a different device"
            ));
            return;
        }
        if !mb.store.is_valid() {
            return;
        }
        if let Err(msg) = validate_draw(
            call_name,
            kind,
            mb.usage,
            indirect_offset,
            1,
            mb.store.size(),
        ) {
            self.fail(msg);
            return;
        }
        self.commands.push(BundleCmd::DrawIndirect {
            kind,
            store: Arc::clone(&mb.store),
            usage: mb.usage,
            device_id: mb.shared.device_id(),
            offset: indirect_offset,
        });
    }
}

impl RenderBundleEncoderInterface for MetalRenderBundleEncoder {
    fn set_pipeline(&mut self, pipeline: &DispatchRenderPipeline) {
        if self.error.is_some() {
            return;
        }
        let Some(rp) = pipeline.as_custom::<RenderPipeline>() else {
            self.fail("RenderBundleEncoder::set_pipeline: pipeline does not belong to Rune's Metal backend");
            return;
        };
        if rp.shared.device_id() != self.shared.device_id() {
            self.fail("RenderBundleEncoder::set_pipeline: pipeline belongs to a different device");
            return;
        }
        if rp.raw.state.is_none() {
            self.pipeline = None;
            self.pipeline_oom = true;
            self.commands.push(BundleCmd::SetPipeline(Arc::clone(&rp.raw)));
            return;
        }
        if let Err(msg) = check_pipeline_compatible(
            &self.context,
            &rp.raw.pass_context,
            rp.raw.writes_depth,
            rp.raw.writes_stencil,
        ) {
            self.fail(format!("RenderBundleEncoder::set_pipeline: {msg}"));
            return;
        }
        self.pipeline = Some(Arc::clone(&rp.raw));
        self.pipeline_oom = false;
        self.commands.push(BundleCmd::SetPipeline(Arc::clone(&rp.raw)));
    }

    fn set_bind_group(
        &mut self,
        index: u32,
        bind_group: Option<&DispatchBindGroup>,
        offsets: &[wgpu::DynamicOffset],
    ) {
        if self.error.is_some() {
            return;
        }
        if index as usize >= GROUPS {
            self.fail(super::unsupported_message(format_args!("bind group {index}")));
            return;
        }
        let Some(bg) = bind_group else {
            if !offsets.is_empty() {
                self.fail(format!(
                    "RenderBundleEncoder::set_bind_group: unbinding group {index} requires 0 dynamic offsets, got {}",
                    offsets.len()
                ));
                return;
            }
            self.commands.push(BundleCmd::SetBindGroup {
                index,
                group: None,
                offsets: 0..0,
            });
            return;
        };
        let Some(bg) = bg.as_custom::<BindGroup>() else {
            self.fail("RenderBundleEncoder::set_bind_group: bind group does not belong to Rune's Metal backend");
            return;
        };
        if bg.raw.device_id != self.shared.device_id() {
            self.fail("RenderBundleEncoder::set_bind_group: bind group belongs to a different device");
            return;
        }
        if !bg.raw.invalid && offsets.len() != bg.raw.dynamic_count {
            self.fail(format!(
                "RenderBundleEncoder::set_bind_group: group {index} expects {} dynamic offsets, got {}",
                bg.raw.dynamic_count,
                offsets.len()
            ));
            return;
        }
        let start = self.dynamic_offsets.len();
        self.dynamic_offsets.extend_from_slice(offsets);
        let end = self.dynamic_offsets.len();
        self.commands.push(BundleCmd::SetBindGroup {
            index,
            group: Some(Arc::clone(&bg.raw)),
            offsets: start..end,
        });
    }

    fn set_index_buffer(
        &mut self,
        buffer: &DispatchBuffer,
        index_format: wgpu::IndexFormat,
        offset: wgpu::BufferAddress,
        size: Option<wgpu::BufferSize>,
    ) {
        if self.error.is_some() {
            return;
        }
        let Some(mb) = buffer.as_custom::<MetalBuffer>() else {
            self.fail("RenderBundleEncoder::set_index_buffer: buffer does not belong to Rune's Metal backend");
            return;
        };
        if mb.shared.device_id() != self.shared.device_id() {
            self.fail("RenderBundleEncoder::set_index_buffer: buffer belongs to a different device");
            return;
        }
        if !mb.store.is_valid() {
            self.index_bound = false;
            self.index_oom = true;
            self.index_limit = 0;
            self.commands.push(BundleCmd::SetIndexBuffer {
                store: Arc::clone(&mb.store),
                format: index_format,
                offset,
            });
            return;
        }
        match validate_index_buffer(mb.usage, index_format, offset, size, mb.store.size()) {
            Ok(limit) => {
                self.index_bound = true;
                self.index_oom = false;
                self.index_limit = limit;
                self.commands.push(BundleCmd::SetIndexBuffer {
                    store: Arc::clone(&mb.store),
                    format: index_format,
                    offset,
                });
            }
            Err(msg) => self.fail(format!("RenderBundleEncoder::set_index_buffer: {msg}")),
        }
    }

    fn set_vertex_buffer(
        &mut self,
        slot: u32,
        buffer: Option<&DispatchBuffer>,
        offset: wgpu::BufferAddress,
        size: Option<wgpu::BufferSize>,
    ) {
        if self.error.is_some() {
            return;
        }
        if slot as usize >= VERTEX_SLOTS {
            self.fail(super::unsupported_message(format_args!("vertex buffer slot {slot}")));
            return;
        }
        let Some(buffer) = buffer else {
            if offset != 0 || size.is_some() {
                self.fail(format!(
                    "RenderBundleEncoder::set_vertex_buffer: unbinding slot {slot} requires offset 0 and no size"
                ));
                return;
            }
            self.commands.push(BundleCmd::SetVertexBuffer {
                slot,
                store: None,
                offset: 0,
            });
            return;
        };
        let Some(mb) = buffer.as_custom::<MetalBuffer>() else {
            self.fail("RenderBundleEncoder::set_vertex_buffer: buffer does not belong to Rune's Metal backend");
            return;
        };
        if mb.shared.device_id() != self.shared.device_id() {
            self.fail("RenderBundleEncoder::set_vertex_buffer: buffer belongs to a different device");
            return;
        }
        if !mb.store.is_valid() {
            self.commands.push(BundleCmd::SetVertexBuffer {
                slot,
                store: Some(Arc::clone(&mb.store)),
                offset,
            });
            return;
        }
        if let Err(msg) = validate_vertex_buffer(mb.usage, offset, size, mb.store.size()) {
            self.fail(format!("RenderBundleEncoder::set_vertex_buffer: {msg}"));
            return;
        }
        self.commands.push(BundleCmd::SetVertexBuffer {
            slot,
            store: Some(Arc::clone(&mb.store)),
            offset,
        });
    }

    fn set_immediates(&mut self, offset: u32, data: &[u8]) {
        if self.error.is_some() || self.pipeline_oom {
            return;
        }
        let Some(pipeline) = &self.pipeline else {
            self.fail("RenderBundleEncoder::set_immediates: no render pipeline bound");
            return;
        };
        if let Err(msg) = validate_immediates(
            offset,
            data.len(),
            pipeline.layout.immediates,
            super::MAX_IMMEDIATE_SIZE,
        ) {
            self.fail(format!("RenderBundleEncoder::set_immediates: {msg}"));
            return;
        }
        if data.is_empty() {
            return;
        }
        let start = self.immediates.len();
        self.immediates.extend_from_slice(data);
        let end = self.immediates.len();
        self.commands.push(BundleCmd::SetImmediates {
            offset,
            data: start..end,
        });
    }

    fn draw(&mut self, vertices: Range<u32>, instances: Range<u32>) {
        if self.error.is_some() || self.pipeline_oom {
            return;
        }
        if self.pipeline.is_none() {
            self.fail("RenderBundleEncoder::draw: no render pipeline bound");
            return;
        }
        if !vertices.is_empty() && !instances.is_empty() {
            self.commands.push(BundleCmd::Draw { vertices, instances });
        }
    }

    fn draw_indexed(&mut self, indices: Range<u32>, base_vertex: i32, instances: Range<u32>) {
        if self.error.is_some() || self.pipeline_oom {
            return;
        }
        if self.pipeline.is_none() {
            self.fail("RenderBundleEncoder::draw_indexed: no render pipeline bound");
            return;
        }
        if self.index_oom {
            return;
        }
        if !self.index_bound {
            self.fail("RenderBundleEncoder::draw_indexed: no index buffer bound");
            return;
        }
        if let Err(msg) = validate_indexed_draw_range(&indices, self.index_limit) {
            self.fail(format!("RenderBundleEncoder::draw_indexed: {msg}"));
            return;
        }
        if !indices.is_empty() && !instances.is_empty() {
            self.commands.push(BundleCmd::DrawIndexed {
                indices,
                base_vertex,
                instances,
            });
        }
    }

    fn draw_indirect(
        &mut self,
        indirect_buffer: &DispatchBuffer,
        indirect_offset: wgpu::BufferAddress,
    ) {
        self.record_indirect(
            "RenderBundleEncoder::draw_indirect",
            IndirectDrawKind::Draw,
            indirect_buffer,
            indirect_offset,
        );
    }

    fn draw_indexed_indirect(
        &mut self,
        indirect_buffer: &DispatchBuffer,
        indirect_offset: wgpu::BufferAddress,
    ) {
        self.record_indirect(
            "RenderBundleEncoder::draw_indexed_indirect",
            IndirectDrawKind::DrawIndexed,
            indirect_buffer,
            indirect_offset,
        );
    }

    fn finish(self, desc: &wgpu::RenderBundleDescriptor<'_>) -> DispatchRenderBundle {
        let device_id = self.shared.device_id();
        let name = desc
            .label
            .or(self.label.as_deref())
            .unwrap_or("render bundle");
        let state = match self.error {
            Some(EncoderError::Pending(msg)) => {
                let full = format!("{name}: {msg}");
                self.shared.report(wgpu::ErrorFilter::Validation, full.clone());
                BundleState::Invalid(full)
            }
            Some(EncoderError::Reported(msg)) => BundleState::Invalid(msg),
            None => BundleState::Valid(RecordedBundle {
                context: self.context,
                commands: self.commands.into_boxed_slice(),
                dynamic_offsets: self.dynamic_offsets.into_boxed_slice(),
                immediates: self.immediates.into_boxed_slice(),
            }),
        };
        DispatchRenderBundle::custom(MetalRenderBundle { device_id, state })
    }

    fn finish_boxed(
        self: Box<Self>,
        desc: &wgpu::RenderBundleDescriptor<'_>,
    ) -> DispatchRenderBundle {
        (*self).finish(desc)
    }
}

/// Replays each render bundle onto `pass`, validating device ownership, bundle validity, and
/// attachment compatibility while isolating pipeline/bind-group/vertex/index/immediate state
/// before and after every bundle.
pub(super) fn execute_bundles(
    pass: &mut MetalPass,
    bundles: &mut dyn Iterator<Item = &DispatchRenderBundle>,
) {
    if !pass.is_open() {
        return;
    }
    let shared = pass.shared_arc();
    let pass_device_id = shared.device_id();
    for dispatch in bundles {
        pass.reset_bundle_state();
        if !pass.is_open() {
            return;
        }
        let Some(bundle) = dispatch.as_custom::<MetalRenderBundle>() else {
            shared.report(
                wgpu::ErrorFilter::Validation,
                "RenderPass::execute_bundles: render bundle does not belong to Rune's Metal backend".into(),
            );
            continue;
        };
        if bundle.device_id != pass_device_id {
            shared.report(
                wgpu::ErrorFilter::Validation,
                "RenderPass::execute_bundles: render bundle belongs to a different device".into(),
            );
            continue;
        }
        let recorded = match &bundle.state {
            BundleState::Valid(recorded) => recorded,
            BundleState::Invalid(reason) => {
                shared.report(
                    wgpu::ErrorFilter::Validation,
                    format!("RenderPass::execute_bundles: invalid render bundle ({reason})"),
                );
                continue;
            }
        };
        if let Err(msg) = check_bundle_compatible(pass.pass_context(), &recorded.context) {
            shared.report(
                wgpu::ErrorFilter::Validation,
                format!("RenderPass::execute_bundles: {msg}"),
            );
            continue;
        }
        for cmd in &recorded.commands {
            match cmd {
                BundleCmd::SetPipeline(pipeline) => pass.set_pipeline_raw(pipeline),
                BundleCmd::SetBindGroup { index, group, offsets } => {
                    let slice = recorded.dynamic_offsets.get(offsets.clone()).unwrap_or(&[]);
                    pass.set_bind_group_raw(*index, group.as_ref(), slice);
                }
                BundleCmd::SetIndexBuffer { store, format, offset } => {
                    pass.set_index_buffer_raw(store, *format, *offset);
                }
                BundleCmd::SetVertexBuffer { slot, store, offset } => {
                    pass.set_vertex_buffer_raw(*slot, store.as_ref(), *offset);
                }
                BundleCmd::SetImmediates { offset, data } => {
                    if let Some(bytes) = recorded.immediates.get(data.clone()) {
                        pass.set_immediates_raw(*offset, bytes);
                    }
                }
                BundleCmd::Draw { vertices, instances } => {
                    pass.draw_raw(vertices.clone(), instances.clone());
                }
                BundleCmd::DrawIndexed { indices, base_vertex, instances } => {
                    pass.draw_indexed_raw(indices.clone(), *base_vertex, instances.clone());
                }
                BundleCmd::DrawIndirect { kind, store, usage, device_id, offset } => {
                    let call_name = match kind {
                        IndirectDrawKind::Draw => "RenderBundle::draw_indirect",
                        IndirectDrawKind::DrawIndexed => "RenderBundle::draw_indexed_indirect",
                    };
                    pass.draw_indirect_raw(call_name, *kind, store, *usage, *device_id, *offset, 1);
                }
            }
            if !pass.is_open() {
                return;
            }
        }
        pass.reset_bundle_state();
    }
}
