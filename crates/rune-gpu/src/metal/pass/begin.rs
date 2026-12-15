//! Opening a render pass: attachment setup, lazy-init load promotion and encoder creation.

#![allow(unsafe_code)]

use std::sync::Arc;

#[cfg(debug_assertions)]
use objc2_foundation::NSString;
#[cfg(debug_assertions)]
use objc2_metal::MTLCommandEncoder;
use objc2_metal::{MTLClearColor, MTLLoadAction, MTLStoreAction};
use rune_core::sync::Mutex;

use crate::bundle_check::{MAX_COLOR_ATTACHMENTS, PassContext};
use crate::lazy_init::{Effect, Event, LoadKind, StoreKind, Subresource, SubresourceRange};
use super::super::clear::flush_pass_pending_discards;
use super::super::compute::open_pass_encoder;
use super::super::encode::Rec;
use super::super::query;
use super::super::resource::{MetalView, TextureRaw, ViewRaw};
use super::super::submit::Keep;
use super::MetalPass;

fn view(view: &wgpu::TextureView) -> &MetalView { view.as_custom::<MetalView>().expect("a Metal texture view") }

fn view_matches_sub(v: &wgpu::TextureView, tex: &Arc<TextureRaw>, sub: Subresource) -> bool {
    let raw = &view(v).raw;
    raw.texture.as_ref().is_some_and(|t| Arc::ptr_eq(t, tex))
        && raw.range.base_mip == sub.mip
        && raw.range.base_layer == sub.layer
}

fn load_action<V>(op: wgpu::LoadOp<V>, on_clear: impl FnOnce(V)) -> MTLLoadAction {
    match op {
        wgpu::LoadOp::Clear(v) => { on_clear(v); MTLLoadAction::Clear }
        wgpu::LoadOp::Load => MTLLoadAction::Load,
        wgpu::LoadOp::DontCare(_) => MTLLoadAction::DontCare,
    }
}

fn store_action(op: wgpu::StoreOp, resolve: bool) -> MTLStoreAction {
    match (op, resolve) {
        (wgpu::StoreOp::Store, true) => MTLStoreAction::StoreAndMultisampleResolve,
        (wgpu::StoreOp::Discard, true) => MTLStoreAction::MultisampleResolve,
        (wgpu::StoreOp::Store, false) => MTLStoreAction::Store,
        (wgpu::StoreOp::Discard, false) => MTLStoreAction::DontCare,
    }
}

fn retain_view(keep: &mut Keep, target: Arc<ViewRaw>) {
    if let Some(uses) = &target.uses { keep.use_texture(uses); }
    keep.push(target);
}

fn resolve_lazy_load_op<V>(
    rec: &Mutex<Rec>,
    target: &ViewRaw,
    mut load_op: wgpu::LoadOp<V>,
    store_op: wgpu::StoreOp,
    zero: V,
) -> wgpu::LoadOp<V> {
    let Some(tex) = &target.texture else { return load_op };
    let Some(lazy) = &tex.lazy_init else { return load_op };
    let sub = Subresource { mip: target.range.base_mip, layer: target.range.base_layer };
    let range = SubresourceRange::single(sub.mip, sub.layer);
    if tex.is_shared() {
        let mut rec_guard = rec.lock();
        let pending_discard = rec_guard.has_pending_discard(tex, sub);
        let pending_init = rec_guard.has_pending_init(tex, sub);
        match load_op {
            wgpu::LoadOp::Clear(_) => {}
            wgpu::LoadOp::Load => {
                if pending_discard {
                    load_op = wgpu::LoadOp::Clear(zero);
                } else if !pending_init {
                    rec_guard.record_pending_cpu_zero(tex, range);
                }
            }
            wgpu::LoadOp::DontCare(_) => {
                if pending_discard || (!pending_init && lazy.has_uninit()) {
                    load_op = wgpu::LoadOp::Clear(zero);
                }
            }
        }
        match store_op {
            wgpu::StoreOp::Store => rec_guard.record_pending_init(tex, range),
            wgpu::StoreOp::Discard => rec_guard.record_pending_discard(tex, sub),
        }
        return load_op;
    }
    let pending = {
        let mut rec_guard = rec.lock();
        let pending = rec_guard.has_pending_init(tex, sub);
        if pending && store_op == wgpu::StoreOp::Discard {
            rec_guard.cancel_pending_init(tex, sub);
        }
        pending
    };
    if !pending && lazy.has_uninit() {
        let load = match load_op {
            wgpu::LoadOp::Clear(_) => LoadKind::Clear,
            wgpu::LoadOp::Load => LoadKind::Load,
            wgpu::LoadOp::DontCare(_) => LoadKind::DontCare,
        };
        let store = match store_op {
            wgpu::StoreOp::Store => StoreKind::Store,
            wgpu::StoreOp::Discard => StoreKind::Discard,
        };
        let mut promote = false;
        for effect in lazy.step(Event::Attach { sub, load, store }) {
            if let Effect::PromoteLoadToClear = effect {
                promote = true;
            }
        }
        if promote {
            load_op = wgpu::LoadOp::Clear(zero);
        }
    }
    load_op
}

impl MetalPass {
    pub(in crate::metal) fn begin(rec: Arc<Mutex<Rec>>, desc: &wgpu::RenderPassDescriptor<'_>) -> Self {
        let shared = rec.lock().shared_arc();
        let max_color_attachments = shared.max_color_attachments;
        if desc.color_attachments.len() > max_color_attachments {
            shared.report(
                wgpu::ErrorFilter::Validation,
                super::super::unsupported_message(format_args!("more than {max_color_attachments} color attachments")),
            );
            return Self::invalid(rec);
        }
        let valid_colors = desc.color_attachments.iter().flatten().all(|a| {
            view(a.view).raw.raw.is_some() && a.resolve_target.is_none_or(|r| view(r).raw.raw.is_some())
        });
        let valid_ds = desc.depth_stencil_attachment.as_ref().is_none_or(|ds| view(ds.view).raw.raw.is_some());
        if !(valid_colors && valid_ds) { return Self::invalid(rec) }
        for (i, attachment) in desc.color_attachments.iter().enumerate() {
            let Some(attachment) = attachment else { continue };
            let Some(resolve) = attachment.resolve_target else { continue };
            let target_mtl = view(attachment.view).raw.mtl_format;
            let resolve_mtl = view(resolve).raw.mtl_format;
            if target_mtl != resolve_mtl {
                shared.report(
                    wgpu::ErrorFilter::Validation,
                    format!(
                        "RenderPass: color attachment {i} pixel format ({target_mtl:?}) does not match resolve_target pixel format ({resolve_mtl:?})"
                    ),
                );
                return Self::invalid(rec);
            }
        }
        let mut d = shared.pool.lease_render_pass_desc();
        let mut keep = shared.keep_list();
        let mut drawable = false;
        if !query::attach_render_timestamps(&shared, d.raw(), &mut keep, desc.timestamp_writes.as_ref()) {
            shared.recycle(keep);
            return Self::invalid(rec);
        }
        if desc.timestamp_writes.is_some() && shared.counter_caps.timestamp_stage {
            d.mark_timestamps();
        }
        let Ok(occlusion) = query::attach_render_occlusion(&shared, d.raw(), &mut keep, desc.occlusion_query_set) else {
            shared.recycle(keep);
            return Self::invalid(rec);
        };
        if occlusion.is_some() {
            d.mark_occlusion();
        }
        let is_attached = |tex: &Arc<TextureRaw>, sub: Subresource| {
            desc.color_attachments.iter().flatten().any(|a| {
                view_matches_sub(a.view, tex, sub)
                    || a.resolve_target.is_some_and(|r| view_matches_sub(r, tex, sub))
            }) || desc
                .depth_stencil_attachment
                .as_ref()
                .is_some_and(|ds| view_matches_sub(ds.view, tex, sub))
        };
        if !flush_pass_pending_discards(&rec, is_attached) {
            shared.recycle(keep);
            return Self::invalid(rec);
        }
        let mut color_formats = [None; MAX_COLOR_ATTACHMENTS];
        let mut compact_xr = [None; MAX_COLOR_ATTACHMENTS];
        let mut sample_count = None;
        for (i, attachment) in desc.color_attachments.iter().enumerate() {
            let Some(attachment) = attachment else { continue };
            let target = view(attachment.view).raw.clone();
            if i < MAX_COLOR_ATTACHMENTS {
                color_formats[i] = Some(target.format);
                compact_xr[i] = super::super::format::compact_format_of_mtl(target.mtl_format);
            }
            sample_count.get_or_insert(target.sample_count.max(1));
            let resolve = attachment.resolve_target.map(|r| view(r).raw.clone());
            d.mark_color(i);
            // SAFETY: `i < desc.color_attachments.len() <= shared.max_color_attachments <= 8`, checked above.
            let color = unsafe { d.raw().colorAttachments().objectAtIndexedSubscript(i) };
            color.setTexture(target.raw.as_deref());
            if let Some(slice) = attachment.depth_slice { color.setDepthPlane(slice as usize); }
            if let Some(resolve) = &resolve { color.setResolveTexture(resolve.raw.as_deref()); }
            let load_op = resolve_lazy_load_op(&rec, &target, attachment.ops.load, attachment.ops.store, wgpu::Color::TRANSPARENT);
            color.setLoadAction(load_action(load_op, |c| color.setClearColor(MTLClearColor { red: c.r, green: c.g, blue: c.b, alpha: c.a })));
            color.setStoreAction(store_action(attachment.ops.store, resolve.is_some()));
            drawable |= target.drawable;
            retain_view(&mut keep, target);
            if let Some(resolve) = resolve {
                if let Some(tex) = &resolve.texture && let Some(lazy) = &tex.lazy_init {
                    let range = SubresourceRange::single(resolve.range.base_mip, resolve.range.base_layer);
                    if tex.is_shared() {
                        rec.lock().record_pending_init(tex, range);
                    } else if lazy.has_uninit() {
                        let _ = lazy.step(Event::WriteFull(range));
                    }
                }
                drawable |= resolve.drawable;
                retain_view(&mut keep, resolve);
            }
        }
        let mut ds_format = None;
        let (mut depth_read_only, mut stencil_read_only) = (false, false);
        if let Some(ds) = &desc.depth_stencil_attachment {
            let target = view(ds.view).raw.clone();
            ds_format = Some(target.format);
            sample_count.get_or_insert(target.sample_count.max(1));
            depth_read_only = !target.format.has_depth_aspect() || ds.depth_ops.is_none();
            stencil_read_only = !target.format.has_stencil_aspect() || ds.stencil_ops.is_none();
            let has_depth = target.format.has_depth_aspect() && target.aspect != wgpu::TextureAspect::StencilOnly;
            let has_stencil = target.format.has_stencil_aspect() && target.aspect != wgpu::TextureAspect::DepthOnly;
            if has_depth {
                let (load_op, store_op) = ds.depth_ops.map_or((wgpu::LoadOp::Load, wgpu::StoreOp::Store), |o| (o.load, o.store));
                let load_op = resolve_lazy_load_op(&rec, &target, load_op, store_op, 0.0);
                d.mark_depth();
                let depth = d.raw().depthAttachment();
                depth.setTexture(target.raw.as_deref());
                depth.setLoadAction(load_action(load_op, |v| depth.setClearDepth(f64::from(v))));
                depth.setStoreAction(store_action(store_op, false));
            }
            if has_stencil {
                let (mut load_op, store_op) = ds.stencil_ops.map_or((wgpu::LoadOp::Load, wgpu::StoreOp::Store), |o| (o.load, o.store));
                if !has_depth { load_op = resolve_lazy_load_op(&rec, &target, load_op, store_op, 0); }
                d.mark_stencil();
                let stencil = d.raw().stencilAttachment();
                stencil.setTexture(target.raw.as_deref());
                stencil.setLoadAction(load_action(load_op, |v| stencil.setClearStencil(v)));
                stencil.setStoreAction(store_action(store_op, false));
            }
            retain_view(&mut keep, target);
        }
        let Some((raw, keep)) = open_pass_encoder(&rec, &shared, keep, desc.label, "render", drawable, |cb| shared.render_encoder(cb, d.raw())) else {
            return Self::invalid(rec);
        };
        drop(d);
        let context = PassContext::new(
            &color_formats[..desc.color_attachments.len().min(MAX_COLOR_ATTACHMENTS)],
            ds_format, sample_count.unwrap_or(1), desc.multiview_mask, depth_read_only, stencil_read_only,
        );
        #[cfg(debug_assertions)]
        raw.setLabel(Some(&NSString::from_str(desc.label.unwrap_or("rune metal render pass"))));
        let bindings = shared.pool.take_pass_bindings();
        Self::new(rec, Some(raw), context, compact_xr, keep, bindings, occlusion)
    }
}

pub(in crate::metal) struct DirectColorAttachment<'a> {
    pub view: &'a MetalView,
    pub depth_slice: Option<u32>,
    pub resolve_target: Option<&'a MetalView>,
    pub ops: wgpu::Operations<wgpu::Color>,
}

pub(in crate::metal) struct DirectDepthStencilAttachment<'a> {
    pub view: &'a MetalView,
    pub depth_ops: Option<wgpu::Operations<f32>>,
    pub stencil_ops: Option<wgpu::Operations<u32>>,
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

impl MetalPass {
    /// Opens a real native `MTLRenderCommandEncoder` directly from concrete `MetalView`
    /// attachments with zero `wgpu::custom::Dispatch*` vtables.
    pub(in crate::metal) fn begin_direct(
        rec: Arc<Mutex<Rec>>,
        desc: &DirectRenderPassDesc<'_>,
    ) -> Self {
        let shared = rec.lock().shared_arc();
        let max_color_attachments = shared.max_color_attachments;
        if desc.color_attachments.len() > max_color_attachments {
            shared.report(
                wgpu::ErrorFilter::Validation,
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
        for (i, attachment) in desc.color_attachments.iter().enumerate() {
            let Some(attachment) = attachment else { continue };
            let target = attachment.view.raw.clone();
            if i < MAX_COLOR_ATTACHMENTS {
                color_formats[i] = Some(target.format);
                compact_xr[i] = super::super::format::compact_format_of_mtl(target.mtl_format);
            }
            sample_count.get_or_insert(target.sample_count.max(1));
            let resolve = attachment.resolve_target.map(|r| r.raw.clone());
            d.mark_color(i);
            // SAFETY: `i < desc.color_attachments.len() <= max_color_attachments <= 8`.
            let color = unsafe { d.raw().colorAttachments().objectAtIndexedSubscript(i) };
            color.setTexture(target.raw.as_deref());
            if let Some(slice) = attachment.depth_slice {
                color.setDepthPlane(slice as usize);
            }
            if let Some(resolve) = &resolve {
                color.setResolveTexture(resolve.raw.as_deref());
            }
            let load_op = resolve_lazy_load_op(
                &rec,
                &target,
                attachment.ops.load,
                attachment.ops.store,
                wgpu::Color::TRANSPARENT,
            );
            color.setLoadAction(load_action(load_op, |c| {
                color.setClearColor(MTLClearColor {
                    red: c.r,
                    green: c.g,
                    blue: c.b,
                    alpha: c.a,
                });
            }));
            color.setStoreAction(store_action(attachment.ops.store, resolve.is_some()));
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
            depth_read_only = !target.format.has_depth_aspect() || ds.depth_ops.is_none();
            stencil_read_only = !target.format.has_stencil_aspect() || ds.stencil_ops.is_none();
            let has_depth = target.format.has_depth_aspect()
                && target.aspect != wgpu::TextureAspect::StencilOnly;
            let has_stencil = target.format.has_stencil_aspect()
                && target.aspect != wgpu::TextureAspect::DepthOnly;
            if has_depth {
                let (load_op, store_op) = ds
                    .depth_ops
                    .map_or((wgpu::LoadOp::Load, wgpu::StoreOp::Store), |o| (o.load, o.store));
                let load_op = resolve_lazy_load_op(&rec, &target, load_op, store_op, 0.0);
                d.mark_depth();
                let depth = d.raw().depthAttachment();
                depth.setTexture(target.raw.as_deref());
                depth.setLoadAction(load_action(load_op, |v| depth.setClearDepth(f64::from(v))));
                depth.setStoreAction(store_action(store_op, false));
            }
            if has_stencil {
                let (mut load_op, store_op) = ds
                    .stencil_ops
                    .map_or((wgpu::LoadOp::Load, wgpu::StoreOp::Store), |o| (o.load, o.store));
                if !has_depth {
                    load_op = resolve_lazy_load_op(&rec, &target, load_op, store_op, 0);
                }
                d.mark_stencil();
                let stencil = d.raw().stencilAttachment();
                stencil.setTexture(target.raw.as_deref());
                stencil.setLoadAction(load_action(load_op, |v| stencil.setClearStencil(v)));
                stencil.setStoreAction(store_action(store_op, false));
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
            |cb| shared.render_encoder(cb, d.raw()),
        ) else {
            return Self::invalid(rec);
        };
        drop(d);
        let context = PassContext::new(
            &color_formats[..desc.color_attachments.len().min(MAX_COLOR_ATTACHMENTS)],
            ds_format,
            sample_count.unwrap_or(1),
            desc.multiview_mask,
            depth_read_only,
            stencil_read_only,
        );
        #[cfg(debug_assertions)]
        raw.setLabel(Some(&NSString::from_str(
            desc.label.unwrap_or("rune metal render pass"),
        )));
        let bindings = shared.pool.take_pass_bindings();
        Self::new(rec, Some(raw), context, compact_xr, keep, bindings, occlusion)
    }
}