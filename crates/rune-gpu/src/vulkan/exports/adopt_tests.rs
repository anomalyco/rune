//! Tests for raw-handle Vulkan instance/device/queue adoption, non-owning teardown, queue locking,
//! and external `VkImage` import.

use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use crate::types::{
    Color, DeviceDescriptor, Extent3d, InstanceDescriptor, LoadOp, Operations, PollType,
    RequestAdapterOptions, StoreOp, TextureDimension, TextureFormat, TextureTransition,
    TextureUsages, TextureUses, TextureViewDescriptor,
};

use super::super::vk_ffi as vk;
use super::{
    CommandEncoderDescriptor, Instance, RenderPassColorAttachment, RenderPassDescriptor,
    TextureDescriptor, VkAdoptDeviceDesc, VkAdoptInstanceDesc, VkCreateInstanceError,
};

struct DropOrder {
    seq: Arc<AtomicUsize>,
    slot: Arc<AtomicUsize>,
}

impl Drop for DropOrder {
    fn drop(&mut self) {
        let n = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
        self.slot.store(n, Ordering::SeqCst);
    }
}

fn sample_tex_desc<'a>() -> TextureDescriptor<'a> {
    TextureDescriptor {
        label: Some("external-vk-tex"),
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
fn from_raw_vk_instance_rejects_null_and_invalid_version() {
    let bad_ver = VkAdoptInstanceDesc::new(0, 0, &[]);
    // SAFETY: rejected before touching any Vulkan handle.
    let err = unsafe { Instance::from_raw_vk_instance(&bad_ver, None) }
        .expect_err("api_version 0 must fail");
    assert!(matches!(err, VkCreateInstanceError::InvalidApiVersion(0)));

    let null_inst = VkAdoptInstanceDesc::new(0, vk::API_VERSION_1_0, &[]);
    // SAFETY: zero handle is explicitly rejected without dereferencing.
    assert!(unsafe { Instance::from_raw_vk_instance(&null_inst, None) }.is_err());
}

#[test]
fn adopt_raw_vk_device_preserves_owner_and_drop_order() {
    let owner_inst = Instance::new(InstanceDescriptor::new_without_display_handle());
    let Some(raw_inst) = owner_inst.try_raw_vk_instance_handle() else { return };
    let Ok(owner_adapter) = owner_inst
        .request_adapter(&RequestAdapterOptions::default())
        .into_inner()
    else {
        return;
    };
    let (owner_dev, owner_queue) = owner_adapter
        .request_device(&DeviceDescriptor::default())
        .into_inner()
        .expect("open owner Vulkan device");

    let raw_phd = owner_adapter
        .try_raw_vk_physical_device_handle()
        .expect("raw VkPhysicalDevice");
    let raw_dev = owner_dev.try_raw_vk_device_handle().expect("raw VkDevice");
    let qf = owner_dev.graphics_queue_family();
    // SAFETY: reads the raw queue handle without performing Vulkan commands.
    let raw_q = unsafe { owner_queue.with_raw_vk_queue_locked(|q| q) }.expect("raw VkQueue");
    assert_ne!(raw_q, 0);

    let inst_exts: Vec<&core::ffi::CStr> = owner_inst
        .raw
        .as_ref()
        .expect("loaded instance")
        .shared
        .enabled_extensions
        .clone();
    let dev_exts: Vec<&core::ffi::CStr> = owner_dev.0.shared.enabled_extensions.clone();

    let seq = Arc::new(AtomicUsize::new(0));
    let inst_drop = Arc::new(AtomicUsize::new(0));
    let dev_drop = Arc::new(AtomicUsize::new(0));

    let inst_desc = VkAdoptInstanceDesc::new(raw_inst, owner_dev.instance_api_version(), &inst_exts);
    // SAFETY: `raw_inst` is a live `VkInstance` owned by `owner_inst` for the whole test.
    let adopted_inst = unsafe {
        Instance::from_raw_vk_instance(
            &inst_desc,
            Some(Box::new(DropOrder { seq: Arc::clone(&seq), slot: Arc::clone(&inst_drop) })),
        )
    }
    .expect("adopt VkInstance");
    assert_eq!(adopted_inst.try_raw_vk_instance_handle(), Some(raw_inst));

    // SAFETY: zero handle is explicitly rejected.
    assert!(unsafe { adopted_inst.adapter_from_raw_vk_physical_device(0) }.is_none());
    // SAFETY: `raw_phd` belongs to `raw_inst`.
    let adopted_adapter = unsafe { adopted_inst.adapter_from_raw_vk_physical_device(raw_phd) }
        .expect("wrap VkPhysicalDevice");
    assert_eq!(adopted_adapter.try_raw_vk_physical_device_handle(), Some(raw_phd));

    // Reject null device, null queue, and out-of-range queue family.
    let bad_dev = VkAdoptDeviceDesc::new(0, raw_q, qf, &dev_exts);
    // SAFETY: zero device handle is rejected before use.
    assert!(unsafe { adopted_adapter.adopt_raw_vk_device(&bad_dev, &DeviceDescriptor::default(), None) }.is_err());
    let bad_q = VkAdoptDeviceDesc::new(raw_dev, 0, qf, &dev_exts);
    // SAFETY: zero queue handle is rejected before use.
    assert!(unsafe { adopted_adapter.adopt_raw_vk_device(&bad_q, &DeviceDescriptor::default(), None) }.is_err());
    let bad_qf = VkAdoptDeviceDesc::new(raw_dev, raw_q, u32::MAX, &dev_exts);
    // SAFETY: out-of-range queue family is rejected before loading device functions.
    assert!(unsafe { adopted_adapter.adopt_raw_vk_device(&bad_qf, &DeviceDescriptor::default(), None) }.is_err());

    let adopt_desc = VkAdoptDeviceDesc::new(raw_dev, raw_q, qf, &dev_exts)
        .with_timeline_semaphore(owner_dev.uses_timeline_semaphore());
    // SAFETY: `raw_dev`/`raw_q` belong to `owner_dev`/`owner_queue`, kept alive for this test, and
    // this test executes all submissions sequentially on one thread.
    let (adopted_dev, adopted_queue) = unsafe {
        adopted_adapter.adopt_raw_vk_device(
            &adopt_desc,
            &DeviceDescriptor::default(),
            Some(Box::new(DropOrder { seq: Arc::clone(&seq), slot: Arc::clone(&dev_drop) })),
        )
    }
    .expect("adopt VkDevice and VkQueue");
    assert!(adopted_dev.is_externally_created_vk_device());
    assert_eq!(adopted_dev.try_raw_vk_device_handle(), Some(raw_dev));
    // SAFETY: reads the raw queue handle without performing Vulkan commands.
    assert_eq!(unsafe { adopted_queue.with_raw_vk_queue_locked(|q| q) }, Some(raw_q));

    let desc = sample_tex_desc();
    let cb_called_on_err = Arc::new(AtomicBool::new(false));
    let cb_flag = Arc::clone(&cb_called_on_err);
    // SAFETY: zero image handle is rejected without invoking `drop_callback`.
    assert!(
        unsafe {
            adopted_dev.texture_from_raw_vk_image(
                0,
                &desc,
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL.as_raw() as u32,
                Some(Box::new(move || cb_flag.store(true, Ordering::SeqCst))),
            )
        }
        .is_err()
    );
    assert!(!cb_called_on_err.load(Ordering::SeqCst));

    let owner_tex = owner_dev.create_texture(&desc);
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

    let raw_img = owner_tex.try_raw_vk_image_handle().expect("raw VkImage");
    let tex_released = Arc::new(AtomicBool::new(false));
    let tex_flag = Arc::clone(&tex_released);
    let shader_read = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL.as_raw() as u32;
    // SAFETY: `raw_img` is a live `VkImage` on `raw_dev` in `SHADER_READ_ONLY_OPTIMAL`.
    let imported = unsafe {
        adopted_dev.texture_from_raw_vk_image(
            raw_img,
            &desc,
            shader_read,
            Some(Box::new(move || tex_flag.store(true, Ordering::SeqCst))),
        )
    }
    .expect("import external VkImage");
    assert_eq!(imported.try_raw_vk_image_handle(), Some(raw_img));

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
                    load: LoadOp::Clear(Color::RED),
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
    drop(view);
    drop(imported);
    adopted_dev
        .poll(PollType::Wait { submission_index: Some(sub), timeout: None })
        .expect("wait for adopted Vulkan submission");
    assert!(tex_released.load(Ordering::SeqCst));

    // Drop adopted instance first; device keep-alive must still drop strictly before instance's.
    drop(adopted_adapter);
    drop(adopted_inst);
    assert_eq!(inst_drop.load(Ordering::SeqCst), 0);
    drop(adopted_queue);
    drop(adopted_dev);
    assert_eq!(dev_drop.load(Ordering::SeqCst), 1);
    assert_eq!(inst_drop.load(Ordering::SeqCst), 2);

    // Owner must remain valid because adopted handles do not call vkDestroyDevice/Instance.
    let enc = owner_dev.create_command_encoder(&CommandEncoderDescriptor::default());
    let owner_sub = owner_queue.submit(core::iter::once(enc.finish()));
    owner_dev
        .poll(PollType::Wait { submission_index: Some(owner_sub), timeout: None })
        .expect("owner Vulkan queue remains live after adopted handles drop");
}
