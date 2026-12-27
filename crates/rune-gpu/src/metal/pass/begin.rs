//! Opening a render pass: attachment setup, lazy-init load promotion and encoder creation.

#![allow(unsafe_code)]

use std::sync::Arc;

#[cfg(debug_assertions)]
use rune_objc::NSString;
use rune_objc::metal::{MTLClearColor, MTLLoadAction, MTLPixelFormat, MTLStoreAction};
use rune_core::sync::Mutex;

use super::context::{MAX_COLOR_ATTACHMENTS, PassContext};
use crate::lazy_init::{Effect, Event, LoadKind, StoreKind, Subresource, SubresourceRange};
use crate::render_pass_check::{
    AttachmentViewInfo, ColorAttachmentCheck, DepthStencilAttachmentCheck, RenderPassLimits,
    validate_render_pass_attachments,
};
use super::super::Shared;
use super::super::clear::flush_pass_pending_discards;
use super::super::compute::open_pass_encoder;
use super::super::encode::Rec;
use super::super::external_texture::view_matches_device;
use super::super::query;
use super::super::resource::{MetalView, TextureRaw, ViewRaw};
use super::super::submit::Keep;
use super::MetalPass;

fn load_action<V>(op: crate::types::LoadOp<V>, on_clear: impl FnOnce(V)) -> MTLLoadAction {
    match op {
        crate::types::LoadOp::Clear(v) => { on_clear(v); MTLLoadAction::Clear }
        crate::types::LoadOp::Load => MTLLoadAction::Load,
        crate::types::LoadOp::DontCare(_) => MTLLoadAction::DontCare,
    }
}

fn store_action(op: crate::types::StoreOp, resolve: bool) -> MTLStoreAction {
    match (op, resolve) {
        (crate::types::StoreOp::Store, true) => MTLStoreAction::StoreAndMultisampleResolve,
        (crate::types::StoreOp::Discard, true) => MTLStoreAction::MultisampleResolve,
        (crate::types::StoreOp::Store, false) => MTLStoreAction::Store,
        (crate::types::StoreOp::Discard, false) => MTLStoreAction::DontCare,
    }
}

fn retain_view(keep: &mut Keep, target: Arc<ViewRaw>) {
    if let Some(uses) = &target.uses { keep.use_texture(uses); }
    keep.push(target);
}

fn resolve_lazy_load_op<V>(
    rec: &Mutex<Rec>,
    target: &ViewRaw,
    mut load_op: crate::types::LoadOp<V>,
    store_op: crate::types::StoreOp,
    zero: V,
) -> crate::types::LoadOp<V> {
    let Some(tex) = &target.texture else { return load_op };
    let Some(lazy) = &tex.lazy_init else { return load_op };
    let sub = Subresource { mip: target.range.base_mip, layer: target.range.base_layer };
    let range = SubresourceRange::single(sub.mip, sub.layer);
    if tex.is_shared() {
        let mut rec_guard = rec.lock();
        let pending_discard = rec_guard.has_pending_discard(tex, sub);
        let pending_init = rec_guard.has_pending_init(tex, sub);
        match load_op {
            crate::types::LoadOp::Clear(_) => {}
            crate::types::LoadOp::Load => {
                if pending_discard {
                    load_op = crate::types::LoadOp::Clear(zero);
                } else if !pending_init {
                    rec_guard.record_pending_cpu_zero(tex, range);
                }
            }
            crate::types::LoadOp::DontCare(_) => {
                if pending_discard || (!pending_init && lazy.has_uninit()) {
                    load_op = crate::types::LoadOp::Clear(zero);
                }
            }
        }
        match store_op {
            crate::types::StoreOp::Store => rec_guard.record_pending_init(tex, range),
            crate::types::StoreOp::Discard => rec_guard.record_pending_discard(tex, sub),
        }
        return load_op;
    }
    let pending = {
        let mut rec_guard = rec.lock();
        let pending = rec_guard.has_pending_init(tex, sub);
        if pending && store_op == crate::types::StoreOp::Discard {
            rec_guard.cancel_pending_init(tex, sub);
        }
        pending
    };
    if !pending && lazy.has_uninit() {
        let load = match load_op {
            crate::types::LoadOp::Clear(_) => LoadKind::Clear,
            crate::types::LoadOp::Load => LoadKind::Load,
            crate::types::LoadOp::DontCare(_) => LoadKind::DontCare,
        };
        let store = match store_op {
            crate::types::StoreOp::Store => StoreKind::Store,
            crate::types::StoreOp::Discard => StoreKind::Discard,
        };
        let mut promote = false;
        for effect in lazy.step(Event::Attach { sub, load, store }) {
            if let Effect::PromoteLoadToClear = effect {
                promote = true;
            }
        }
        if promote {
            load_op = crate::types::LoadOp::Clear(zero);
        }
    }
    load_op
}

pub(in crate::metal) struct DirectColorAttachment<'a> {
    pub view: &'a MetalView,
    pub depth_slice: Option<u32>,
    pub resolve_target: Option<&'a MetalView>,
    pub ops: crate::types::Operations<crate::types::Color>,
}

pub(in crate::metal) struct DirectDepthStencilAttachment<'a> {
    pub view: &'a MetalView,
    pub depth_ops: Option<crate::types::Operations<f32>>,
    pub stencil_ops: Option<crate::types::Operations<u32>>,
}

pub(in crate::metal) struct DirectRenderPassDesc<'a> {
    pub label: Option<&'a str>,
    pub color_attachments: &'a [Option<DirectColorAttachment<'a>>],
    pub depth_stencil_attachment: Option<DirectDepthStencilAttachment<'a>>,
    pub timestamp_writes: Option<(&'a query::QuerySet, Option<u32>, Option<u32>)>,
    pub occlusion_query_set: Option<&'a query::QuerySet>,
    pub multiview_mask: Option<std::num::NonZeroU32>,
}

fn direct_view_matches_sub(v: &MetalView, tex: &Arc<TextureRaw>, sub: Subresource) -> bool {
    v.raw.texture.as_ref().is_some_and(|t| Arc::ptr_eq(t, tex))
        && v.raw.range.base_mip == sub.mip
        && v.raw.range.base_layer == sub.layer
}

fn attachment_view_info(shared: &Shared, view: &ViewRaw) -> AttachmentViewInfo {
    AttachmentViewInfo {
        format: view.format,
        aspect: view.aspect,
        dimension: view.dimension,
        sample_count: view.sample_count,
        usage: view.usage,
        mip_level_count: view.range.mips,
        array_layer_count: view.range.layers,
        mip_extent: view.mip_extent,
        same_device: view_matches_device(shared, view),
        compact_format: super::super::format::compact_format_of_mtl(view.mtl_format),
        parent_is_combined_depth_stencil: view.mtl_format == MTLPixelFormat::Depth32Float_Stencil8
            || view.mtl_format == MTLPixelFormat::X32_Stencil8,
    }
}

impl MetalPass {
    /// Opens a real native `MTLRenderCommandEncoder` directly from concrete `MetalView`
    /// attachments with zero `crate::types::custom::Dispatch*` vtables.
    pub(in crate::metal) fn begin_direct(
        rec: Arc<Mutex<Rec>>,
        desc: &DirectRenderPassDesc<'_>,
    ) -> Self {
        let shared = rec.lock().shared_arc();
        let max_color_attachments = shared.max_color_attachments.min(MAX_COLOR_ATTACHMENTS);
        if desc.color_attachments.len() > max_color_attachments {
            shared.report(
                crate::types::ErrorFilter::Validation,
                super::super::unsupported_message(format_args!(
                    "more than {max_color_attachments} color attachments"
                )),
            );
            return Self::invalid(rec);
        }
        let valid_colors = desc.color_attachments.iter().flatten().all(|a| {
            a.view.raw.raw.is_some() && a.resolve_target.is_none_or(|r| r.raw.raw.is_some())
        });
        let valid_ds = desc
            .depth_stencil_attachment
            .as_ref()
            .is_none_or(|ds| ds.view.raw.raw.is_some());
        if !(valid_colors && valid_ds) {
            // Same-device invalid views already reported at creation, but a foreign device's
            // failed view has never reported on this device and still triggers a cross-device error.
            let all_same_device = desc.color_attachments.iter().flatten().all(|a| {
                view_matches_device(&shared, &a.view.raw)
                    && a.resolve_target
                        .is_none_or(|r| view_matches_device(&shared, &r.raw))
            }) && desc
                .depth_stencil_attachment
                .as_ref()
                .is_none_or(|ds| view_matches_device(&shared, &ds.view.raw));
            if !all_same_device {
                shared.report(
                    crate::types::ErrorFilter::Validation,
                    format!(
                        "{}: render pass attachment belongs to a different device",
                        desc.label.unwrap_or("render pass"),
                    ),
                );
            }
            return Self::invalid(rec);
        }
        let mut color_checks = [None; MAX_COLOR_ATTACHMENTS];
        for (dst, slot) in color_checks.iter_mut().zip(desc.color_attachments) {
            if let Some(a) = slot {
                *dst = Some(ColorAttachmentCheck {
                    view: attachment_view_info(&shared, &a.view.raw),
                    depth_slice: a.depth_slice,
                    resolve_target: a
                        .resolve_target
                        .map(|r| attachment_view_info(&shared, &r.raw)),
                });
            }
        }
        let ds_check = desc
            .depth_stencil_attachment
            .as_ref()
            .map(|ds| DepthStencilAttachmentCheck {
                view: attachment_view_info(&shared, &ds.view.raw),
                depth_ops: ds.depth_ops,
                stencil_ops: ds.stencil_ops,
            });
        let limits = RenderPassLimits {
            max_color_attachments,
            max_color_attachment_bytes_per_sample: shared.max_color_attachment_bytes_per_sample,
            // `MetalTexture::new` permits `Depth32FloatStencil8` under default empty features
            // (Metal natively supports `Depth32Float_Stencil8`), matching Vulkan's texture check.
            device_features: shared.device_features
                | crate::types::Features::DEPTH32FLOAT_STENCIL8,
        };
        if let Err(msg) = validate_render_pass_attachments(
            desc.label,
            limits,
            &color_checks[..desc.color_attachments.len()],
            ds_check,
            desc.multiview_mask,
        ) {
            shared.report(crate::types::ErrorFilter::Validation, msg);
            return Self::invalid(rec);
        }
        let mut d = shared.pool.lease_render_pass_desc();
        let mut keep = shared.keep_list();
        let mut drawable = false;
        if !query::attach_render_timestamps_direct(&shared, d.raw(), &mut keep, desc.timestamp_writes) {
            shared.recycle(keep);
            return Self::invalid(rec);
        }
        if desc.timestamp_writes.is_some() && shared.counter_caps.timestamp_stage {
            d.mark_timestamps();
        }
        let Ok(occlusion) = query::attach_render_occlusion_direct(&shared, d.raw(), &mut keep, desc.occlusion_query_set) else {
            shared.recycle(keep);
            return Self::invalid(rec);
        };
        if occlusion.is_some() {
            d.mark_occlusion();
        }
        let is_attached = |tex: &Arc<TextureRaw>, sub: Subresource| {
            desc.color_attachments.iter().flatten().any(|a| {
                direct_view_matches_sub(a.view, tex, sub)
                    || a.resolve_target
                        .is_some_and(|r| direct_view_matches_sub(r, tex, sub))
            }) || desc
                .depth_stencil_attachment
                .as_ref()
                .is_some_and(|ds| direct_view_matches_sub(ds.view, tex, sub))
        };
        if !flush_pass_pending_discards(&rec, is_attached) {
            shared.recycle(keep);
            return Self::invalid(rec);
        }
        let mut color_formats = [None; MAX_COLOR_ATTACHMENTS];
        let mut compact_xr = [None; MAX_COLOR_ATTACHMENTS];
        let mut sample_count = None;
        let mut rt_extent = None;
        for (i, attachment) in desc.color_attachments.iter().enumerate() {
            let Some(attachment) = attachment else { continue };
            let target = attachment.view.raw.clone();
            if i < MAX_COLOR_ATTACHMENTS {
                color_formats[i] = Some(target.format);
                compact_xr[i] = super::super::format::compact_format_of_mtl(target.mtl_format);
            }
            sample_count.get_or_insert(target.sample_count.max(1));
            crate::pass_validate::merge_attachment_extent(&mut rt_extent, target.extent);
            let resolve = attachment.resolve_target.map(|r| r.raw.clone());
            d.mark_color(i);
            // SAFETY: `i < desc.color_attachments.len() <= max_color_attachments <= 8`.
            let color = unsafe { d.raw().color_attachments().object_at_indexed_subscript(i) };
            color.set_texture(target.raw.as_deref());
            if let Some(slice) = attachment.depth_slice {
                color.set_depth_plane(slice as usize);
            }
            if let Some(resolve) = &resolve {
                color.set_resolve_texture(resolve.raw.as_deref());
            }
            let load_op = resolve_lazy_load_op(
                &rec,
                &target,
                attachment.ops.load,
                attachment.ops.store,
                crate::types::Color::TRANSPARENT,
            );
            color.set_load_action(load_action(load_op, |c| {
                color.set_clear_color(MTLClearColor {
                    red: c.r,
                    green: c.g,
                    blue: c.b,
                    alpha: c.a,
                });
            }));
            color.set_store_action(store_action(attachment.ops.store, resolve.is_some()));
            drawable |= target.drawable;
            retain_view(&mut keep, target);
            if let Some(resolve) = resolve {
                drawable |= resolve.drawable;
                retain_view(&mut keep, resolve);
            }
        }
        let mut ds_format = None;
        let (mut depth_read_only, mut stencil_read_only) = (false, false);
        if let Some(ds) = &desc.depth_stencil_attachment {
            let target = ds.view.raw.clone();
            ds_format = Some(target.format);
            sample_count.get_or_insert(target.sample_count.max(1));
            crate::pass_validate::merge_attachment_extent(&mut rt_extent, target.extent);
            depth_read_only = !target.format.has_depth_aspect() || ds.depth_ops.is_none();
            stencil_read_only = !target.format.has_stencil_aspect() || ds.stencil_ops.is_none();
            let has_depth = target.format.has_depth_aspect()
                && target.aspect != crate::types::TextureAspect::StencilOnly;
            let has_stencil = target.format.has_stencil_aspect()
                && target.aspect != crate::types::TextureAspect::DepthOnly;
            if has_depth {
                let (load_op, store_op) = ds
                    .depth_ops
                    .map_or((crate::types::LoadOp::Load, crate::types::StoreOp::Store), |o| (o.load, o.store));
                let load_op = resolve_lazy_load_op(&rec, &target, load_op, store_op, 0.0);
                d.mark_depth();
                let depth = d.raw().depth_attachment();
                depth.set_texture(target.raw.as_deref());
                depth.set_load_action(load_action(load_op, |v| depth.set_clear_depth(f64::from(v))));
                depth.set_store_action(store_action(store_op, false));
            }
            if has_stencil {
                let (mut load_op, store_op) = ds
                    .stencil_ops
                    .map_or((crate::types::LoadOp::Load, crate::types::StoreOp::Store), |o| (o.load, o.store));
                if !has_depth {
                    load_op = resolve_lazy_load_op(&rec, &target, load_op, store_op, 0);
                }
                d.mark_stencil();
                let stencil = d.raw().stencil_attachment();
                stencil.set_texture(target.raw.as_deref());
                stencil.set_load_action(load_action(load_op, |v| stencil.set_clear_stencil(v)));
                stencil.set_store_action(store_action(store_op, false));
            }
            retain_view(&mut keep, target);
        }
        let Some((raw, keep)) = open_pass_encoder(
            &rec,
            &shared,
            keep,
            desc.label,
            "render",
            drawable,
            // SAFETY: `open_pass_encoder` yields an uncommitted `cb` with no active encoder, and
            // `d` was built from validated render-pass attachments above.
            |cb| unsafe { shared.render_encoder(cb, d.raw()) },
        ) else {
            return Self::invalid(rec);
        };
        drop(d);
        // Match `resolve_lazy_load_op` and `clear::mark_range_initialized`: defer `Shared`
        // resolve targets via `pending_inits` (so dropped unsubmitted encoders never publish them
        // and `prepare_pending_cpu_zeroes` observes earlier submissions in order), and commit
        // `Private` resolve targets eagerly after `open_pass_encoder` succeeds so pre-recorded
        // split encoders (`[A, B]`) do not bake a lazy-clear pass or `LoadOp::Clear` into `B`.
        let mut rec_guard = None;
        for attachment in desc.color_attachments.iter().flatten() {
            if let Some(resolve) = attachment.resolve_target
                && let Some(tex) = &resolve.raw.texture
            {
                let range = SubresourceRange::single(
                    resolve.raw.range.base_mip,
                    resolve.raw.range.base_layer,
                );
                if tex.is_shared() {
                    rec_guard
                        .get_or_insert_with(|| rec.lock())
                        .record_pending_init(tex, range);
                } else if let Some(lazy) = &tex.lazy_init
                    && lazy.has_uninit()
                {
                    let effects = lazy.step(Event::WriteFull(range));
                    debug_assert!(
                        effects.is_empty(),
                        "Event::WriteFull never emits lazy-clear effects"
                    );
                }
            }
        }
        drop(rec_guard);
        let context = PassContext::new(
            &color_formats[..desc.color_attachments.len().min(MAX_COLOR_ATTACHMENTS)],
            ds_format,
            sample_count.unwrap_or(1),
            desc.multiview_mask,
            depth_read_only,
            stencil_read_only,
        );
        #[cfg(debug_assertions)]
        raw.set_label(Some(&NSString::from_str(
            desc.label.unwrap_or("rune metal render pass"),
        )));
        let bindings = shared.pool.take_pass_bindings();
        let device = super::super::binding::PassDeviceInfo::from_shared(&shared);
        Self::new(rec, device, Some(raw), context, rt_extent.unwrap_or((0, 0)), compact_xr, keep, bindings, occlusion)
    }
}

#[cfg(test)]
#[path = "begin_tests.rs"]
mod tests;
