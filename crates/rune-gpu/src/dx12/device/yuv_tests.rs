//! DX12 packed 4:4:4 YCbCr (`AYUV` / `Y410`) probing, validation, SRV mapping, and copy tests.

use super::Dx12Instance;
use crate::dx12::{map_texture_format, map_texture_format_srv};
use crate::types::{
    CommandEncoderDescriptor, DeviceDescriptor, Extent3d, Features, InstanceFlags, Origin3d,
    PollType,
    TexelCopyBufferLayout, TextureAspect, TextureDescriptor, TextureDimension,
    TextureFormat as Tf, TextureFormatFeatureFlags, TextureUsages, TextureViewDescriptor,
};
use crate::win_com::dxgi::{
    DXGI_FORMAT_AYUV, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_FORMAT_Y410,
};

#[test]
fn packed_444_yuv_format_mappings_validation_and_warp_copy() {
    assert_eq!(map_texture_format(Tf::AYUV), DXGI_FORMAT_AYUV);
    assert_eq!(map_texture_format(Tf::Y410), DXGI_FORMAT_Y410);
    assert_eq!(map_texture_format_srv(Tf::AYUV, TextureAspect::All), DXGI_FORMAT_R8G8B8A8_UNORM);
    assert_eq!(map_texture_format_srv(Tf::Y410, TextureAspect::All), DXGI_FORMAT_R10G10B10A2_UNORM);

    let instance = Dx12Instance::new(InstanceFlags::empty()).expect("create Dx12Instance");
    for adapter in instance.enumerate_adapters() {
        let _ = adapter.features();
        assert!(adapter.precreated.lock().unwrap().is_none(), "features() must stay zero-device");
    }

    let warp = instance.request_warp_adapter().expect("select WARP adapter");
    let (device, queue) = warp.request_device(&DeviceDescriptor::default()).expect("default dev");
    let basic = TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_SRC | TextureUsages::COPY_DST;
    let odd = Extent3d { width: 6, height: 5, depth_or_array_layers: 1 };

    for (format, flag) in [
        (Tf::AYUV, Features::TEXTURE_FORMAT_AYUV),
        (Tf::Y410, Features::TEXTURE_FORMAT_Y410),
    ] {
        assert_eq!(format.required_features(), flag);
        assert_eq!(format.block_copy_size(None), Some(4));
        assert_eq!(format.size_multiple_requirement(), (1, 1));
        assert!(!format.is_multi_planar_format());
        assert!(!format.has_color_aspect());
        assert!(format.guaranteed_format_features(Features::empty()).allowed_usages.is_empty());

        let caps = format.guaranteed_format_features(flag);
        assert_eq!(caps.allowed_usages, basic);
        assert!(caps.flags.contains(TextureFormatFeatureFlags::FILTERABLE));

        // Invalid dimensions, usages, mips, and MSAA are rejected before resource creation.
        let mk = |dimension, size, mip_level_count, sample_count, usage| TextureDescriptor {
            label: Some("dx12_packed_444_yuv"),
            size,
            mip_level_count,
            sample_count,
            dimension,
            format,
            usage,
            view_formats: &[][..],
        };
        assert!(device.create_texture(&mk(TextureDimension::D2, odd, 1, 1, basic | TextureUsages::RENDER_ATTACHMENT)).is_err());
        assert!(device.create_texture(&mk(TextureDimension::D2, odd, 1, 1, basic | TextureUsages::STORAGE_BINDING)).is_err());
        assert!(device.create_texture(&mk(TextureDimension::D1, Extent3d { width: 6, height: 1, depth_or_array_layers: 1 }, 1, 1, basic)).is_err());
        assert!(device.create_texture(&mk(TextureDimension::D3, odd, 1, 1, basic)).is_err());
        assert!(device.create_texture(&mk(TextureDimension::D2, odd, 2, 1, basic)).is_err());
        assert!(device.create_texture(&mk(TextureDimension::D2, odd, 1, 4, basic)).is_err());

        if !device.features().contains(flag) {
            continue;
        }
        let src = device.create_texture(&mk(TextureDimension::D2, odd, 1, 1, basic)).expect("create src");
        let dst = device.create_texture(&mk(TextureDimension::D2, odd, 1, 1, basic)).expect("create dst");
        let _view = dst.create_view(&TextureViewDescriptor::default()).expect("create SRV");

        let bytes = vec![0x80u8; (odd.width * odd.height * 4) as usize];
        queue
            .write_texture(
                &src,
                0,
                Origin3d::ZERO,
                &bytes,
                TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(odd.width * 4), rows_per_image: None },
                odd,
            )
            .expect("write_texture packed 4:4:4");
        let mut enc = device
            .create_command_encoder(&CommandEncoderDescriptor { label: Some("yuv copy") })
            .expect("create encoder");
        enc.copy_texture_to_texture(&src, 0, Origin3d::ZERO, &dst, 0, Origin3d::ZERO, odd)
            .expect("copy same format");
        queue.submit(std::iter::once(enc.finish().expect("finish"))).expect("submit");
        device.poll(PollType::wait_indefinitely()).expect("poll");
    }
}
