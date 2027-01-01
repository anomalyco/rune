//! Tests for raw-pointer DX12 factory/device/queue adoption, accessors, and texture import.

use core::ptr;

use crate::types::{
    Backends, Color, DeviceDescriptor, Extent3d, InstanceDescriptor, LoadOp, Operations, PollType,
    RequestAdapterOptions, StoreOp, TextureDimension, TextureFormat, TextureTransition,
    TextureUsages, TextureUses, TextureViewDescriptor,
};
use crate::win_com::DxWrapper;
use crate::win_com::d3d12::{
    D3D12_COMMAND_LIST_TYPE, D3D12_COMMAND_QUEUE_DESC, D3D12_COMMAND_QUEUE_FLAG_NONE,
    D3D12_COMMAND_QUEUE_PRIORITY_NORMAL, D3D12_RESOURCE_STATE_COPY_DEST,
    D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
    D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE, ID3D12CommandQueue,
};

use super::{
    CommandEncoderDescriptor, Instance, RenderPassColorAttachment, RenderPassDescriptor,
    TextureDescriptor,
};

fn sample_tex_desc<'a>() -> TextureDescriptor<'a> {
    TextureDescriptor {
        label: Some("external-dx12-tex"),
        size: Extent3d { width: 8, height: 8, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::TEXTURE_BINDING | TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    }
}

#[test]
fn adopt_raw_d3d12_rejects_null_and_disabled_backend() {
    let mut disabled_factory = InstanceDescriptor::new_without_display_handle();
    disabled_factory.backends = Backends::empty();
    // SAFETY: null pointer is explicitly rejected without dereferencing.
    assert!(unsafe { Instance::from_raw_dxgi_factory(ptr::null_mut(), disabled_factory) }.is_err());
    let mut disabled = InstanceDescriptor::new_without_display_handle();
    disabled.backends = Backends::empty();
    // SAFETY: null pointer is explicitly rejected without dereferencing.
    assert!(
        unsafe {
            Instance::from_raw_dxgi_factory(
                ptr::null_mut(),
                InstanceDescriptor::new_without_display_handle(),
            )
        }
        .is_err()
    );

    let inst_disabled = Instance::new(disabled);
    // SAFETY: null pointers are explicitly rejected without dereferencing.
    assert!(
        unsafe {
            inst_disabled.adopt_raw_d3d12_device(
                ptr::null_mut(),
                ptr::null_mut(),
                &DeviceDescriptor::default(),
            )
        }
        .is_err()
    );

    let inst = Instance::default();
    // SAFETY: null pointers are explicitly rejected without dereferencing.
    assert!(
        unsafe {
            inst.adopt_raw_d3d12_device(
                ptr::null_mut(),
                ptr::null_mut(),
                &DeviceDescriptor::default(),
            )
        }
        .is_err()
    );
}

#[test]
fn adopt_raw_d3d12_shares_handles_and_transitions_imported_texture() {
    let owner_inst = Instance::new(InstanceDescriptor::new_without_display_handle());
    let Some(factory) = owner_inst.raw_factory() else { return };
    let Ok(owner_adapter) = owner_inst
        .request_adapter(&RequestAdapterOptions::default())
        .into_inner()
    else {
        return;
    };
    let (owner_dev, owner_queue) = owner_adapter
        .request_device(&DeviceDescriptor::default())
        .into_inner()
        .expect("open owner DX12 device");

    // SAFETY: `factory.as_raw()` is a live `IDXGIFactory4`.
    let adopted_inst = unsafe {
        Instance::from_raw_dxgi_factory(
            factory.as_raw(),
            InstanceDescriptor::new_without_display_handle(),
        )
    }
    .expect("adopt DXGI factory");

    let raw_dev = owner_dev.try_raw_d3d12_device_ptr().expect("raw ID3D12Device");
    let raw_q = owner_queue.try_raw_d3d12_queue_ptr().expect("raw ID3D12CommandQueue");

    // Reject a non-direct (compute) queue.
    let compute_desc = D3D12_COMMAND_QUEUE_DESC {
        Type: D3D12_COMMAND_LIST_TYPE(2), // D3D12_COMMAND_LIST_TYPE_COMPUTE
        Priority: D3D12_COMMAND_QUEUE_PRIORITY_NORMAL.0,
        Flags: D3D12_COMMAND_QUEUE_FLAG_NONE,
        NodeMask: 0,
    };
    // SAFETY: creating a compute queue on the live `owner_dev`.
    if let Ok(compute_q) = unsafe {
        owner_dev.raw_d3d12_device().CreateCommandQueue::<ID3D12CommandQueue>(&compute_desc)
    } {
        // SAFETY: both pointers are live COM interfaces; compute queue must be rejected.
        let err = unsafe {
            adopted_inst.adopt_raw_d3d12_device(
                raw_dev,
                compute_q.as_raw(),
                &DeviceDescriptor::default(),
            )
        };
        assert!(err.is_err(), "compute queue must be rejected");
    }

    // SAFETY: `raw_dev` and `raw_q` are live COM interfaces owned by `owner_dev`/`owner_queue`.
    let (_adopted_adapter, adopted_dev, adopted_queue) = unsafe {
        adopted_inst.adopt_raw_d3d12_device(raw_dev, raw_q, &DeviceDescriptor::default())
    }
    .expect("adopt DX12 device and direct queue");

    assert_eq!(adopted_dev.try_raw_d3d12_device_ptr(), Some(raw_dev));
    assert_eq!(adopted_queue.try_raw_d3d12_queue_ptr(), Some(raw_q));
    assert_ne!(adopted_dev.key(), owner_dev.key());

    let desc = sample_tex_desc();
    let srv = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
        | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
    let bad_state = (D3D12_RESOURCE_STATE_COPY_DEST | D3D12_RESOURCE_STATE_COPY_SOURCE).0;

    // SAFETY: null pointer is explicitly rejected without dereferencing.
    assert!(unsafe { adopted_dev.texture_from_raw_d3d12(ptr::null_mut(), &desc, srv.0) }.is_err());

    let owner_tex = owner_dev.create_texture(&desc);
    // Transition owner texture to shader-read before handing off to the adopted device.
    let mut prep = owner_dev.create_command_encoder(&CommandEncoderDescriptor::default());
    prep.transition_resources(
        core::iter::empty(),
        core::iter::once(TextureTransition {
            texture: &owner_tex,
            selector: None,
            state: TextureUses::RESOURCE,
        }),
    );
    let prep_sub = owner_queue.submit(core::iter::once(prep.finish()));
    owner_dev
        .poll(PollType::Wait { submission_index: Some(prep_sub), timeout: None })
        .expect("prep transition");

    let raw_tex = owner_tex.try_raw_d3d12_resource_ptr().expect("raw ID3D12Resource");
    // SAFETY: invalid state is rejected before importing.
    assert!(unsafe { adopted_dev.texture_from_raw_d3d12(raw_tex, &desc, bad_state) }.is_err());

    // SAFETY: `raw_tex` is a live `ID3D12Resource` on `raw_dev` in `srv` state matching `desc`.
    let imported = unsafe { adopted_dev.texture_from_raw_d3d12(raw_tex, &desc, srv.0) }
        .expect("import external D3D12 texture");
    assert_eq!(imported.try_raw_d3d12_resource_ptr(), Some(raw_tex));

    let view = imported.create_view(&TextureViewDescriptor::default());
    let mut enc = adopted_dev.create_command_encoder(&CommandEncoderDescriptor::default());
    {
        let _pass = enc.begin_render_pass(&RenderPassDescriptor {
            label: Some("adopt-clear"),
            color_attachments: &[Some(RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: Operations {
                    load: LoadOp::Clear(Color::BLUE),
                    store: StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
    }
    enc.transition_resources(
        core::iter::empty(),
        core::iter::once(TextureTransition {
            texture: &imported,
            selector: None,
            state: TextureUses::RESOURCE,
        }),
    );
    let sub = adopted_queue.submit(core::iter::once(enc.finish()));
    adopted_dev
        .poll(PollType::Wait { submission_index: Some(sub), timeout: None })
        .expect("wait for adopted DX12 submission");
    assert_eq!(
        imported.raw_dx12().expect("valid dx12 texture").committed_subresource_state(0),
        srv
    );

    drop(view);
    drop(imported);
    drop(adopted_queue);
    drop(adopted_dev);
    drop(adopted_inst);

    let enc = owner_dev.create_command_encoder(&CommandEncoderDescriptor::default());
    let owner_sub = owner_queue.submit(core::iter::once(enc.finish()));
    owner_dev
        .poll(PollType::Wait { submission_index: Some(owner_sub), timeout: None })
        .expect("owner DX12 queue remains live after adopted handles drop");
}
