//! Regression tests for Vulkan query-pool limits, timestamp capability checks, cross-device
//! occlusion guards, pass-timestamp ordering/reporting, attachment validation, and command-buffer
//! finish-failure tracking.

#![forbid(unsafe_code)]

use core::sync::atomic::Ordering;
use std::sync::Arc;

use crate::types::{
    Color, CommandEncoderDescriptor, DeviceDescriptor, ErrorFilter, Extent3d, Features,
    InstanceDescriptor, LoadOp, Operations, PollType, QUERY_SET_MAX_QUERIES, QuerySetDescriptor,
    QueryType, RequestAdapterOptions, StoreOp, TextureDimension, TextureFormat, TextureUsages,
    TextureViewDescriptor, TextureViewDimension,
};

use super::command::{ColorAttachment, DepthStencilAttachment, RenderPassDesc};
use super::query::validate::{
    check_attachment_extent, check_attachment_samples, validate_occlusion_query_set,
    validate_pass_timestamp_writes, validate_query_set_desc, validate_resolve_target,
    validate_timestamp_write,
};
use super::{VulkanError, exports, vk_ffi as vk};

fn open_test_device() -> Option<(exports::Device, exports::Queue)> {
    let instance = exports::Instance::new(InstanceDescriptor::new_without_display_handle());
    let adapter =
        rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions::default()))
            .ok()?;
    rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default())).ok()
}

fn assert_validation(device: &exports::Device, label: &str, f: impl FnOnce()) {
    let scope = device.push_error_scope(ErrorFilter::Validation);
    f();
    assert!(
        rune_core::task::block_on(scope.pop()).is_some(),
        "expected Validation error for: {label}",
    );
}

fn assert_no_validation(device: &exports::Device, label: &str, f: impl FnOnce()) {
    let scope = device.push_error_scope(ErrorFilter::Validation);
    f();
    let err = rune_core::task::block_on(scope.pop());
    assert!(err.is_none(), "unexpected Validation error for {label}: {err:?}");
}

const fn ext(width: u32, height: u32, depth_or_array_layers: u32) -> Extent3d {
    Extent3d { width, height, depth_or_array_layers }
}

fn assert_enc_no_queries(enc: &exports::CommandEncoder, label: &str) {
    let guard = enc.slot().enc.lock().unwrap_or_else(|e| e.into_inner());
    let raw = guard.as_ref().expect("raw encoder");
    assert!(raw.uses.query_ops.is_empty(), "{label}: unexpected query_ops");
    assert!(raw.uses.query_sets.is_empty(), "{label}: unexpected query_sets");
}

#[test]
fn query_set_and_timestamp_pure_validation_matrix() {
    let ts_feat = Features::TIMESTAMP_QUERY;
    let none = Features::empty();
    let other = Features::PIPELINE_CACHE;

    assert_eq!(validate_query_set_desc(QueryType::Occlusion, 1, none).unwrap(), vk::QueryType::OCCLUSION);
    assert_eq!(
        validate_query_set_desc(QueryType::Occlusion, QUERY_SET_MAX_QUERIES, none).unwrap(),
        vk::QueryType::OCCLUSION,
    );
    assert_eq!(validate_query_set_desc(QueryType::Timestamp, 1, ts_feat).unwrap(), vk::QueryType::TIMESTAMP);
    assert_eq!(
        validate_query_set_desc(QueryType::Timestamp, QUERY_SET_MAX_QUERIES, ts_feat).unwrap(),
        vk::QueryType::TIMESTAMP,
    );

    for (ty, count, feat) in [
        (QueryType::Occlusion, 0, ts_feat),
        (QueryType::Timestamp, 0, ts_feat),
        (QueryType::Occlusion, QUERY_SET_MAX_QUERIES + 1, ts_feat),
        (QueryType::Timestamp, QUERY_SET_MAX_QUERIES + 1, ts_feat),
        (QueryType::Occlusion, u32::MAX, ts_feat),
        (QueryType::Timestamp, u32::MAX, ts_feat),
    ] {
        assert!(matches!(validate_query_set_desc(ty, count, feat), Err(VulkanError::InvalidArgument(_))));
    }
    for feat in [none, other] {
        assert!(matches!(validate_query_set_desc(QueryType::Timestamp, 1, feat), Err(VulkanError::Unsupported(_))));
        assert!(matches!(validate_timestamp_write(QueryType::Timestamp, 4, 0, feat), Err(VulkanError::Unsupported(_))));
        assert!(matches!(
            validate_pass_timestamp_writes(QueryType::Timestamp, 4, Some(0), Some(1), feat),
            Err(VulkanError::Unsupported(_)),
        ));
    }

    assert!(validate_timestamp_write(QueryType::Timestamp, 4, 0, ts_feat).is_ok());
    assert!(validate_timestamp_write(QueryType::Timestamp, 4, 3, ts_feat).is_ok());
    for (ty, count, idx) in [
        (QueryType::Occlusion, 4, 0),
        (QueryType::Timestamp, 4, 4),
        (QueryType::Timestamp, 4, u32::MAX),
    ] {
        assert!(matches!(validate_timestamp_write(ty, count, idx, ts_feat), Err(VulkanError::InvalidArgument(_))));
    }

    for (b, e) in [(Some(0), Some(1)), (Some(3), None), (None, Some(2)), (None, None)] {
        assert!(validate_pass_timestamp_writes(QueryType::Timestamp, 4, b, e, ts_feat).is_ok());
    }
    for (ty, b, e) in [
        (QueryType::Timestamp, Some(4), Some(1)),
        (QueryType::Timestamp, Some(0), Some(4)),
        (QueryType::Timestamp, Some(2), Some(2)),
        (QueryType::Occlusion, Some(0), Some(1)),
        (QueryType::Occlusion, None, None),
    ] {
        assert!(matches!(
            validate_pass_timestamp_writes(ty, 4, b, e, ts_feat),
            Err(VulkanError::InvalidArgument(_)),
        ));
    }

    assert!(validate_occlusion_query_set(QueryType::Occlusion).is_ok());
    assert!(matches!(validate_occlusion_query_set(QueryType::Timestamp), Err(VulkanError::InvalidArgument(_))));
}

#[test]
fn attachment_samples_and_resolve_pure_validation_matrix() {
    let mut expected_ext = None;
    assert!(check_attachment_extent(&mut expected_ext, ext(4, 4, 1)).is_ok());
    assert!(check_attachment_extent(&mut expected_ext, ext(4, 4, 2)).is_ok());
    assert_eq!(expected_ext, Some((4, 4)));
    assert!(matches!(check_attachment_extent(&mut expected_ext, ext(8, 4, 1)), Err(VulkanError::InvalidArgument(_))));
    for bad in [ext(0, 4, 1), ext(4, 0, 1)] {
        let mut e = None;
        assert!(matches!(check_attachment_extent(&mut e, bad), Err(VulkanError::InvalidArgument(_))));
    }

    let mut s1 = None;
    assert!(check_attachment_samples(&mut s1, 1).is_ok());
    assert!(check_attachment_samples(&mut s1, 1).is_ok());
    assert_eq!(s1, Some(1));
    assert!(matches!(check_attachment_samples(&mut s1, 4), Err(VulkanError::InvalidArgument(_))));
    let mut s4 = None;
    assert!(check_attachment_samples(&mut s4, 4).is_ok());
    assert!(matches!(check_attachment_samples(&mut s4, 1), Err(VulkanError::InvalidArgument(_))));
    let mut s0 = None;
    assert!(matches!(check_attachment_samples(&mut s0, 0), Err(VulkanError::InvalidArgument(_))));

    let rgba = TextureFormat::Rgba8Unorm;
    assert!(validate_resolve_target(rgba, 4, 1, rgba, 1, 1).is_ok());
    assert!(validate_resolve_target(rgba, 4, 2, rgba, 1, 2).is_ok());
    for (cf, cs, cl, rf, rs, rl) in [
        (rgba, 1, 1, rgba, 1, 1),
        (rgba, 0, 1, rgba, 1, 1),
        (rgba, 4, 1, rgba, 4, 1),
        (rgba, 4, 1, rgba, 0, 1),
        (rgba, 4, 1, TextureFormat::Rgba8UnormSrgb, 1, 1),
        (rgba, 4, 1, TextureFormat::Bgra8Unorm, 1, 1),
        (rgba, 4, 1, rgba, 1, 2),
        (rgba, 4, 2, rgba, 1, 1),
        (rgba, 4, 0, rgba, 1, 0),
    ] {
        assert!(matches!(
            validate_resolve_target(cf, cs, cl, rf, rs, rl),
            Err(VulkanError::InvalidArgument(_)),
        ));
    }
}

#[test]
fn live_query_pool_limits_and_timestamp_capability() {
    let Some((device, _queue)) = open_test_device() else { return };
    let _max_occ = device
        .0
        .create_query_set(&QuerySetDescriptor {
            label: Some("max_occ"),
            ty: QueryType::Occlusion,
            count: QUERY_SET_MAX_QUERIES,
        })
        .expect("max occlusion pool");
    for (label, ty) in [("over_occ", QueryType::Occlusion), ("over_ts", QueryType::Timestamp)] {
        assert!(matches!(
            device.0.create_query_set(&QuerySetDescriptor {
                label: Some(label),
                ty,
                count: QUERY_SET_MAX_QUERIES + 1,
            }),
            Err(VulkanError::InvalidArgument(_)),
        ));
    }
    if device.features().contains(Features::TIMESTAMP_QUERY) {
        let _max_ts = device
            .0
            .create_query_set(&QuerySetDescriptor {
                label: Some("max_ts"),
                ty: QueryType::Timestamp,
                count: QUERY_SET_MAX_QUERIES,
            })
            .expect("max timestamp pool");
    } else {
        assert!(matches!(
            device.0.create_query_set(&QuerySetDescriptor {
                label: Some("no_ts"),
                ty: QueryType::Timestamp,
                count: 1,
            }),
            Err(VulkanError::Unsupported(_)),
        ));
    }
}

#[test]
fn live_cross_device_occlusion_rejected_and_not_retained() {
    let Some((dev_a, _qa)) = open_test_device() else { return };
    let Some((dev_b, _qb)) = open_test_device() else { return };
    let rt_a = dev_a.create_texture(&exports::TextureDescriptor {
        label: Some("rt_a"),
        size: ext(4, 4, 1),
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let rt_a_view = rt_a.create_view(&TextureViewDescriptor::default());
    let oqs_b = dev_b.create_query_set(&QuerySetDescriptor {
        label: Some("oqs_b"),
        ty: QueryType::Occlusion,
        count: 2,
    });
    let bad_oqs = {
        let scope = dev_a.push_error_scope(ErrorFilter::Validation);
        let q = dev_a.create_query_set(&QuerySetDescriptor {
            label: Some("bad_oqs"),
            ty: QueryType::Occlusion,
            count: 0,
        });
        assert!(rune_core::task::block_on(scope.pop()).is_some());
        q
    };
    let ops = Operations { load: LoadOp::Clear(Color::BLACK), store: StoreOp::Store };
    let color = [Some(exports::RenderPassColorAttachment {
        view: &rt_a_view,
        depth_slice: None,
        resolve_target: None,
        ops,
    })];

    let mut enc = dev_a.create_command_encoder(&CommandEncoderDescriptor::default());
    let active_slot = Arc::clone(enc.slot());
    assert_validation(&dev_a, "foreign occlusion_query_set rejected", || {
        let mut rp = enc.begin_render_pass(&exports::RenderPassDescriptor {
            color_attachments: &color,
            occlusion_query_set: Some(&oqs_b),
            ..Default::default()
        });
        assert!(!rp.active);
        assert!(rp.occlusion_query_set.is_none());
        assert!(!active_slot.active_pass.load(Ordering::Acquire));
        rp.begin_occlusion_query(0);
    });
    assert_enc_no_queries(&enc, "foreign occlusion");

    assert_validation(&dev_a, "invalid occlusion_query_set rejected", || {
        let rp = enc.begin_render_pass(&exports::RenderPassDescriptor {
            color_attachments: &color,
            occlusion_query_set: Some(&bad_oqs),
            ..Default::default()
        });
        assert!(!rp.active);
        assert!(rp.occlusion_query_set.is_none());
    });
    assert_enc_no_queries(&enc, "invalid occlusion");

    if dev_a.features().contains(Features::TIMESTAMP_QUERY) {
        let ts_a = dev_a.create_query_set(&QuerySetDescriptor {
            label: Some("ts_a"),
            ty: QueryType::Timestamp,
            count: 2,
        });
        assert_validation(&dev_a, "foreign occlusion with timestamps skips writes", || {
            let rp = enc.begin_render_pass(&exports::RenderPassDescriptor {
                color_attachments: &color,
                timestamp_writes: Some(exports::RenderPassTimestampWrites {
                    query_set: &ts_a,
                    beginning_of_pass_write_index: Some(0),
                    end_of_pass_write_index: Some(1),
                }),
                occlusion_query_set: Some(&oqs_b),
                ..Default::default()
            });
            assert!(!rp.active);
            assert!(rp.occlusion_query_set.is_none());
            assert!(rp.end_timestamp.is_none());
        });
        assert_enc_no_queries(&enc, "foreign occlusion with timestamps");

        assert_validation(&dev_a, "timestamp pool passed as occlusion_query_set", || {
            let rp = enc.begin_render_pass(&exports::RenderPassDescriptor {
                color_attachments: &color,
                occlusion_query_set: Some(&ts_a),
                ..Default::default()
            });
            assert!(!rp.active);
            assert!(rp.occlusion_query_set.is_none());
        });
        assert_enc_no_queries(&enc, "timestamp pool as occlusion");
    }
    drop(enc);

    let raw_oqs_b = oqs_b.raw.as_ref().expect("oqs_b");
    let raw_rt_a_view = rt_a_view.raw.as_ref().expect("rt_a_view");
    let mut raw_enc = dev_a.0.create_command_encoder().expect("raw_enc");
    let mut raw_rp = raw_enc
        .begin_render_pass(&RenderPassDesc {
            color_attachments: &[Some(ColorAttachment { view: raw_rt_a_view, resolve_target: None, ops })],
            depth_stencil_attachment: None,
        })
        .expect("begin raw rp");
    raw_rp.occlusion_query_set = Some(raw_oqs_b.clone());
    assert!(matches!(raw_rp.begin_occlusion_query(0), Err(VulkanError::InvalidArgument(_))));
    assert!(raw_rp.active_occlusion_query.is_none());
    assert!(raw_rp.encoder.uses.query_ops.is_empty());
    assert!(raw_rp.encoder.uses.query_sets.is_empty());
}

#[test]
fn live_pass_timestamps_validated_before_recording_and_end_errors_reported() {
    let Some((dev_a, queue_a)) = open_test_device() else { return };
    let mk_rt = |label, w, h| {
        dev_a.create_texture(&exports::TextureDescriptor {
            label: Some(label),
            size: ext(w, h, 1),
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        })
    };
    let rt_a = mk_rt("rt_a", 4, 4);
    let rt_b = mk_rt("rt_b", 8, 8);
    let v_a = rt_a.create_view(&TextureViewDescriptor::default());
    let v_b = rt_b.create_view(&TextureViewDescriptor::default());
    let bad_view = {
        let scope = dev_a.push_error_scope(ErrorFilter::Validation);
        let t = mk_rt("bad", 0, 0);
        let v = t.create_view(&TextureViewDescriptor::default());
        assert!(rune_core::task::block_on(scope.pop()).is_some());
        v
    };
    let oqs_a = dev_a.create_query_set(&QuerySetDescriptor {
        label: Some("oqs_a"),
        ty: QueryType::Occlusion,
        count: 2,
    });
    let ops = Operations { load: LoadOp::Clear(Color::BLACK), store: StoreOp::Store };
    let att_a = [Some(exports::RenderPassColorAttachment {
        view: &v_a,
        depth_slice: None,
        resolve_target: None,
        ops,
    })];
    let att_mismatch = [
        Some(exports::RenderPassColorAttachment { view: &v_a, depth_slice: None, resolve_target: None, ops }),
        Some(exports::RenderPassColorAttachment { view: &v_b, depth_slice: None, resolve_target: None, ops }),
    ];

    let mut enc = dev_a.create_command_encoder(&CommandEncoderDescriptor::default());
    assert_validation(&dev_a, "mismatched attachments skip occlusion reset", || {
        let rp = enc.begin_render_pass(&exports::RenderPassDescriptor {
            color_attachments: &att_mismatch,
            occlusion_query_set: Some(&oqs_a),
            ..Default::default()
        });
        assert!(!rp.active);
    });
    assert_enc_no_queries(&enc, "mismatched attachments occlusion");

    if !dev_a.features().contains(Features::TIMESTAMP_QUERY) {
        return;
    }
    let ts_a = dev_a.create_query_set(&QuerySetDescriptor {
        label: Some("ts_a"),
        ty: QueryType::Timestamp,
        count: 4,
    });
    assert_validation(&dev_a, "mismatched attachments skip timestamps and reset", || {
        let rp = enc.begin_render_pass(&exports::RenderPassDescriptor {
            color_attachments: &att_mismatch,
            timestamp_writes: Some(exports::RenderPassTimestampWrites {
                query_set: &ts_a,
                beginning_of_pass_write_index: Some(0),
                end_of_pass_write_index: Some(1),
            }),
            occlusion_query_set: Some(&oqs_a),
            ..Default::default()
        });
        assert!(!rp.active);
        assert!(rp.end_timestamp.is_none());
    });
    assert_enc_no_queries(&enc, "mismatched attachments timestamps");

    {
        let rp = enc.begin_render_pass(&exports::RenderPassDescriptor {
            color_attachments: &[Some(exports::RenderPassColorAttachment {
                view: &bad_view,
                depth_slice: None,
                resolve_target: None,
                ops,
            })],
            timestamp_writes: Some(exports::RenderPassTimestampWrites {
                query_set: &ts_a,
                beginning_of_pass_write_index: Some(0),
                end_of_pass_write_index: Some(1),
            }),
            occlusion_query_set: Some(&oqs_a),
            ..Default::default()
        });
        assert!(!rp.active);
    }
    assert_enc_no_queries(&enc, "invalid view skips timestamps");

    for (label, qs, b, e) in [
        ("render pass OOB end timestamp", &ts_a, Some(0), Some(4)),
        ("render pass equal begin/end timestamp", &ts_a, Some(1), Some(1)),
        ("render pass wrong query type", &oqs_a, None, Some(0)),
    ] {
        assert_validation(&dev_a, label, || {
            let rp = enc.begin_render_pass(&exports::RenderPassDescriptor {
                color_attachments: &att_a,
                timestamp_writes: Some(exports::RenderPassTimestampWrites {
                    query_set: qs,
                    beginning_of_pass_write_index: b,
                    end_of_pass_write_index: e,
                }),
                occlusion_query_set: Some(&oqs_a),
                ..Default::default()
            });
            assert!(!rp.active);
            assert!(rp.end_timestamp.is_none());
        });
        assert_enc_no_queries(&enc, label);
    }

    assert_validation(&dev_a, "compute pass OOB end timestamp", || {
        let cp = enc.begin_compute_pass(&exports::ComputePassDescriptor {
            label: Some("bad_cp"),
            timestamp_writes: Some(exports::ComputePassTimestampWrites {
                query_set: &ts_a,
                beginning_of_pass_write_index: Some(0),
                end_of_pass_write_index: Some(4),
            }),
        });
        assert!(!cp.active);
        assert!(cp.end_timestamp.is_none());
    });
    assert!(!enc.slot().active_pass.load(Ordering::Acquire));
    assert_enc_no_queries(&enc, "compute pass OOB end");

    if let Some((dev_b, _qb)) = open_test_device() {
        if dev_b.features().contains(Features::TIMESTAMP_QUERY) {
            let ts_b = dev_b.create_query_set(&QuerySetDescriptor {
                label: Some("ts_b"),
                ty: QueryType::Timestamp,
                count: 2,
            });
            assert_validation(&dev_a, "compute pass cross-device end timestamp", || {
                let cp = enc.begin_compute_pass(&exports::ComputePassDescriptor {
                    label: Some("foreign_cp"),
                    timestamp_writes: Some(exports::ComputePassTimestampWrites {
                        query_set: &ts_b,
                        beginning_of_pass_write_index: None,
                        end_of_pass_write_index: Some(0),
                    }),
                });
                assert!(!cp.active);
            });
            assert_enc_no_queries(&enc, "compute pass foreign ts");
        }
    }

    let raw_ts_a = ts_a.raw.as_ref().expect("ts_a");
    {
        let mut rp = enc.begin_render_pass(&exports::RenderPassDescriptor {
            color_attachments: &att_a,
            ..Default::default()
        });
        assert!(rp.active);
        rp.end_timestamp = Some((raw_ts_a.clone(), 99));
        assert_validation(&dev_a, "exports::RenderPass::drop reports invalid end timestamp", || drop(rp));
    }
    assert!(!enc.slot().active_pass.load(Ordering::Acquire));
    {
        let mut cp = enc.begin_compute_pass(&exports::ComputePassDescriptor::default());
        assert!(cp.active);
        cp.end_timestamp = Some((raw_ts_a.clone(), 99));
        assert_validation(&dev_a, "exports::ComputePass::drop reports invalid end timestamp", || drop(cp));
    }
    assert!(!enc.slot().active_pass.load(Ordering::Acquire));
    assert_enc_no_queries(&enc, "dropped invalid end timestamps");
    drop(enc);

    let raw_v_a = v_a.raw.as_ref().expect("v_a");
    let mut raw_enc = dev_a.0.create_command_encoder().expect("raw_enc");
    {
        let mut rp = raw_enc
            .begin_render_pass(&RenderPassDesc {
                color_attachments: &[Some(ColorAttachment { view: raw_v_a, resolve_target: None, ops })],
                depth_stencil_attachment: None,
            })
            .expect("raw rp");
        rp.end_timestamp = Some((raw_ts_a.clone(), 99));
        assert_validation(&dev_a, "VulkanRenderPass::drop reports invalid end timestamp", || drop(rp));
    }
    {
        let mut cp = raw_enc.begin_compute_pass();
        cp.end_timestamp = Some((raw_ts_a.clone(), 99));
        assert_validation(&dev_a, "VulkanComputePass::drop reports invalid end timestamp", || drop(cp));
    }
    assert!(raw_enc.uses.query_ops.is_empty());
    drop(raw_enc);

    let mut ok_enc = dev_a.create_command_encoder(&CommandEncoderDescriptor::default());
    assert_no_validation(&dev_a, "valid render and compute pass timestamps", || {
        {
            let rp = ok_enc.begin_render_pass(&exports::RenderPassDescriptor {
                color_attachments: &att_a,
                timestamp_writes: Some(exports::RenderPassTimestampWrites {
                    query_set: &ts_a,
                    beginning_of_pass_write_index: Some(0),
                    end_of_pass_write_index: Some(1),
                }),
                occlusion_query_set: Some(&oqs_a),
                ..Default::default()
            });
            assert!(rp.active);
        }
        {
            let cp = ok_enc.begin_compute_pass(&exports::ComputePassDescriptor {
                label: Some("ok_cp"),
                timestamp_writes: Some(exports::ComputePassTimestampWrites {
                    query_set: &ts_a,
                    beginning_of_pass_write_index: Some(2),
                    end_of_pass_write_index: Some(3),
                }),
            });
            assert!(cp.active);
        }
    });
    assert_eq!(ok_enc.slot().enc.lock().unwrap_or_else(|e| e.into_inner()).as_ref().unwrap().uses.query_ops.len(), 5);
    queue_a.submit([ok_enc.finish()]);
    dev_a.poll(PollType::wait_indefinitely()).expect("poll timestamps");
}

#[test]
fn live_attachment_samples_and_resolve_target_validation() {
    let Some((dev, _queue)) = open_test_device() else { return };
    let mk = |label, format, sample_count, layers| {
        dev.0.create_texture(&exports::TextureDescriptor {
            label: Some(label),
            size: ext(4, 4, layers),
            mip_level_count: 1,
            sample_count,
            dimension: TextureDimension::D2,
            format,
            usage: TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        })
    };
    let ops = Operations { load: LoadOp::Clear(Color::BLACK), store: StoreOp::Store };
    let c1 = mk("c1", TextureFormat::Rgba8Unorm, 1, 1).expect("c1");
    let c1_bgra = mk("c1_bgra", TextureFormat::Bgra8Unorm, 1, 1).expect("c1_bgra");
    let c1_arr = mk("c1_arr", TextureFormat::Rgba8Unorm, 1, 2).expect("c1_arr");
    let d1 = mk("d1", TextureFormat::Depth32Float, 1, 1).expect("d1");
    let v_c1 = c1.create_view(&TextureViewDescriptor::default()).expect("v_c1");
    let v_c1_bgra = c1_bgra.create_view(&TextureViewDescriptor::default()).expect("v_c1_bgra");
    let v_c1_arr = c1_arr
        .create_view(&TextureViewDescriptor {
            dimension: Some(TextureViewDimension::D2Array),
            array_layer_count: Some(2),
            ..Default::default()
        })
        .expect("v_c1_arr");
    let v_d1 = d1.create_view(&TextureViewDescriptor::default()).expect("v_d1");

    let assert_clean = |enc: &super::VulkanCommandEncoder, label: &str| {
        assert!(enc.local_images.is_empty(), "{label}: leaked local_images");
        assert!(enc.pending_post_pass_transitions.is_empty(), "{label}: leaked transitions");
        assert!(enc.uses.views.is_empty(), "{label}: leaked views");
        assert_eq!(enc.active_render_extent, None, "{label}: leaked active_render_extent");
    };

    let mut enc = dev.0.create_command_encoder().expect("enc");
    let single_res = [Some(ColorAttachment { view: &v_c1, resolve_target: Some(&v_c1), ops })];
    assert!(matches!(
        enc.begin_render_pass(&RenderPassDesc { color_attachments: &single_res, depth_stencil_attachment: None }),
        Err(VulkanError::InvalidArgument(_)),
    ));
    assert_clean(&enc, "single-sampled resolve");

    let Ok(c4) = mk("c4", TextureFormat::Rgba8Unorm, 4, 1) else { return };
    let v_c4 = c4.create_view(&TextureViewDescriptor::default()).expect("v_c4");

    let bad_colors = [
        Some(ColorAttachment { view: &v_c1, resolve_target: None, ops }),
        Some(ColorAttachment { view: &v_c4, resolve_target: None, ops }),
    ];
    let bad_ds = [Some(ColorAttachment { view: &v_c4, resolve_target: None, ops })];
    let bad_res_samples = [Some(ColorAttachment { view: &v_c4, resolve_target: Some(&v_c4), ops })];
    let bad_res_fmt = [Some(ColorAttachment { view: &v_c4, resolve_target: Some(&v_c1_bgra), ops })];
    let bad_res_layers = [Some(ColorAttachment { view: &v_c4, resolve_target: Some(&v_c1_arr), ops })];
    let ds = DepthStencilAttachment {
        view: &v_d1,
        depth_ops: Some(Operations { load: LoadOp::Clear(1.0), store: StoreOp::Store }),
        stencil_ops: None,
    };

    for (label, atts, ds_att) in [
        ("mismatched color samples", bad_colors.as_slice(), None),
        ("mismatched color/depth samples", bad_ds.as_slice(), Some(ds)),
        ("multisampled resolve target", bad_res_samples.as_slice(), None),
        ("mismatched resolve format", bad_res_fmt.as_slice(), None),
        ("mismatched resolve layers", bad_res_layers.as_slice(), None),
    ] {
        assert!(
            matches!(
                enc.begin_render_pass(&RenderPassDesc { color_attachments: atts, depth_stencil_attachment: ds_att }),
                Err(VulkanError::InvalidArgument(_)),
            ),
            "expected InvalidArgument for {label}",
        );
        assert_clean(&enc, label);
    }

    let ok_resolve = [Some(ColorAttachment { view: &v_c4, resolve_target: Some(&v_c1), ops })];
    let rp = enc
        .begin_render_pass(&RenderPassDesc { color_attachments: &ok_resolve, depth_stencil_attachment: None })
        .expect("valid msaa resolve pass");
    drop(rp);
    assert_eq!(enc.active_render_extent, None);
}

#[test]
fn live_finish_failure_marks_recording_ended_before_drop() {
    let Some((dev, _queue)) = open_test_device() else { return };

    let mut enc = dev.0.create_command_encoder().expect("enc");
    assert!(enc.recording);
    let mut end_calls = 0u32;
    assert!(matches!(
        enc.end_recording_with(|_, _| {
            end_calls += 1;
            Err(vk::Result::ERROR_OUT_OF_HOST_MEMORY)
        }),
        Err(VulkanError::OutOfMemory),
    ));
    assert!(!enc.recording);
    assert_eq!(end_calls, 1);
    enc.discard_with(|_, _| {
        end_calls += 1;
        Ok(())
    });
    assert_eq!(end_calls, 1, "Drop/discard must not re-end a failed command buffer");
    assert!(enc.pool.is_none());
    drop(enc);

    let enc2 = dev.0.create_command_encoder().expect("enc2");
    let mut finish_calls = 0u32;
    assert!(matches!(
        enc2.finish_with(|_, _| {
            finish_calls += 1;
            Err(vk::Result::ERROR_DEVICE_LOST)
        }),
        Err(VulkanError::DeviceLost),
    ));
    assert_eq!(finish_calls, 1);

    let mut enc3 = dev.0.create_command_encoder().expect("enc3");
    let mut abandon_calls = 0u32;
    enc3.discard_with(|_, _| {
        abandon_calls += 1;
        Ok(())
    });
    assert_eq!(abandon_calls, 1);
    assert!(!enc3.recording);
    assert!(enc3.pool.is_none());
    enc3.discard_with(|_, _| {
        abandon_calls += 1;
        Ok(())
    });
    assert_eq!(abandon_calls, 1);
    drop(enc3);

    let enc4 = dev.0.create_command_encoder().expect("enc4 after recycle");
    drop(enc4.finish().expect("finish recycled encoder"));
}

#[test]
fn sparse_color_blend_attachments_respect_independent_blend() {
    use super::pipeline::{ColorTargetDesc, blend_attachment_eq, build_color_blend_attachments};
    use crate::types::{BlendState, ColorWrites};
    let rgba = ColorTargetDesc { format: TextureFormat::Rgba8Unorm, blend: None, write_mask: ColorWrites::ALL };
    let blended = ColorTargetDesc { format: TextureFormat::Rgba8Unorm, blend: Some(BlendState::ALPHA_BLENDING), write_mask: ColorWrites::ALL };
    let sparse = [None, Some(rgba), None, Some(rgba)];
    let shared = build_color_blend_attachments(&sparse, false).expect("matching sparse targets without independentBlend");
    assert_eq!(shared.len(), 4);
    assert_eq!(shared[0].color_write_mask, vk::ColorComponentFlags::R | vk::ColorComponentFlags::G | vk::ColorComponentFlags::B | vk::ColorComponentFlags::A);
    assert!(shared.iter().all(|s| blend_attachment_eq(&shared[0], s)));
    let all_none = build_color_blend_attachments(&[None, None], false).expect("all-None targets");
    assert_eq!(all_none.len(), 2);
    assert!(all_none.iter().all(|s| blend_attachment_eq(s, &vk::PipelineColorBlendAttachmentState::default())));
    assert!(matches!(build_color_blend_attachments(&[Some(rgba), None, Some(blended)], false), Err(VulkanError::InvalidArgument(_))));
    let indep = build_color_blend_attachments(&[None, Some(rgba), Some(blended)], true).expect("distinct sparse targets with independentBlend");
    assert!(blend_attachment_eq(&indep[0], &vk::PipelineColorBlendAttachmentState::default()));
    assert!(!blend_attachment_eq(&indep[0], &indep[1]) && !blend_attachment_eq(&indep[1], &indep[2]));
}

#[derive(Default)]
struct PoolResetLog {
    destroyed_fbs: Vec<vk::Framebuffer>,
    created_infos: Vec<(u32, vk::CommandPoolCreateFlags)>,
    destroyed_pools: Vec<vk::CommandPool>,
    freed_bufs: Vec<vk::CommandBuffer>,
    resets: u32,
    trimmed_pools: Vec<vk::CommandPool>,
}

fn dummy_command_pool(raw_id: u64, family_index: u32) -> super::command::VulkanCommandPool {
    super::command::VulkanCommandPool {
        raw: vk::CommandPool::from_raw(raw_id),
        family_index,
        free: Vec::new(),
        discarded: Vec::new(),
        submitted: Vec::new(),
        framebuffers: Vec::new(),
        pool_trim: super::pipeline::PoolTrimState::Calm,
        current_submission_commands: 0,
    }
}

fn reset_pool_recorded(
    pool: &mut super::command::VulkanCommandPool,
    log: &core::cell::RefCell<PoolResetLog>,
    next_pool: vk::VkResult<vk::CommandPool>,
) {
    pool.reset_after_completion_with(
        |fb| log.borrow_mut().destroyed_fbs.push(fb),
        |info| {
            log.borrow_mut().created_infos.push((info.queue_family_index, info.flags));
            next_pool
        },
        |p| log.borrow_mut().destroyed_pools.push(p),
        |_p, bufs| log.borrow_mut().freed_bufs.extend_from_slice(bufs),
        |_p| {
            log.borrow_mut().resets += 1;
            Ok(())
        },
        |p| log.borrow_mut().trimmed_pools.push(p),
    );
}

#[test]
fn command_pool_steady_state_resets_skip_trim_and_recreate() {
    use core::cell::RefCell;
    use super::pipeline::{COMMAND_SPIKE_MIN, PoolTrimState};

    let mut pool = dummy_command_pool(1, 0);
    let cb = vk::CommandBuffer::from_raw(10);
    let fb = vk::Framebuffer::from_raw(20);
    let log = RefCell::new(PoolResetLog::default());

    for _ in 0..1_000 {
        let active = pool.free.pop().unwrap_or(cb);
        pool.submitted.push(active);
        pool.framebuffers.push(fb);
        pool.current_submission_commands = COMMAND_SPIKE_MIN.min(16);
        reset_pool_recorded(&mut pool, &log, Ok(vk::CommandPool::from_raw(99)));
    }

    let log = log.borrow();
    assert_eq!(log.resets, 1_000);
    assert_eq!(log.destroyed_fbs.len(), 1_000);
    assert!(log.trimmed_pools.is_empty(), "steady-state resets must not call vkTrimCommandPool");
    assert!(log.created_infos.is_empty() && log.destroyed_pools.is_empty() && log.freed_bufs.is_empty());
    assert_eq!(pool.raw, vk::CommandPool::from_raw(1));
    assert_eq!(pool.free, vec![cb]);
    assert!(pool.submitted.is_empty() && pool.discarded.is_empty() && pool.framebuffers.is_empty());
    assert_eq!(pool.current_submission_commands, 0);
    assert_eq!(pool.pool_trim, PoolTrimState::Calm);
}

#[test]
fn command_pool_spike_cooldown_recreates_without_trimming() {
    use core::cell::RefCell;
    use super::pipeline::{COMMAND_SHRINK_FACTOR, COMMAND_SPIKE_MIN, COOLDOWN_RESETS, PoolTrimState};

    let mut pool = dummy_command_pool(1, 2);
    let cb = vk::CommandBuffer::from_raw(11);
    let log = RefCell::new(PoolResetLog::default());
    let peak = COMMAND_SPIKE_MIN * 2;
    let cool = peak / COMMAND_SHRINK_FACTOR;

    pool.submitted.push(cb);
    pool.current_submission_commands = peak;
    reset_pool_recorded(&mut pool, &log, Ok(vk::CommandPool::from_raw(2)));
    assert_eq!(pool.pool_trim, PoolTrimState::Armed { peak });
    assert_eq!(log.borrow().resets, 1);
    assert!(log.borrow().trimmed_pools.is_empty() && log.borrow().created_infos.is_empty());

    for _ in 1..COOLDOWN_RESETS {
        let active = pool.free.pop().unwrap_or(cb);
        pool.submitted.push(active);
        pool.current_submission_commands = cool;
        reset_pool_recorded(&mut pool, &log, Ok(vk::CommandPool::from_raw(2)));
    }
    assert_eq!(log.borrow().resets, COOLDOWN_RESETS);
    assert!(log.borrow().trimmed_pools.is_empty() && log.borrow().created_infos.is_empty());
    assert_eq!(pool.raw, vk::CommandPool::from_raw(1));

    let active = pool.free.pop().unwrap_or(cb);
    pool.submitted.push(active);
    pool.current_submission_commands = cool;
    reset_pool_recorded(&mut pool, &log, Ok(vk::CommandPool::from_raw(2)));

    let log = log.borrow();
    assert_eq!(log.resets, COOLDOWN_RESETS);
    assert_eq!(log.created_infos, vec![(2, vk::CommandPoolCreateFlags::TRANSIENT)]);
    assert_eq!(log.destroyed_pools, vec![vk::CommandPool::from_raw(1)]);
    assert!(log.trimmed_pools.is_empty() && log.freed_bufs.is_empty());
    assert_eq!(pool.raw, vk::CommandPool::from_raw(2));
    assert!(pool.free.is_empty() && pool.submitted.is_empty());
    assert_eq!(pool.pool_trim, PoolTrimState::Calm);
}

#[test]
fn command_pool_recreate_failure_falls_back_to_trim_and_keeps_retry_state() {
    use core::cell::RefCell;
    use super::pipeline::{COMMAND_SHRINK_FACTOR, COMMAND_SPIKE_MIN, COOLDOWN_RESETS, PoolTrimState};

    let cb = vk::CommandBuffer::from_raw(12);
    let peak = COMMAND_SPIKE_MIN * 2;
    let cool = peak / COMMAND_SHRINK_FACTOR;

    // Cooldown recreate failure: reset in place, run trim fallback once, stay Armed for retry.
    let mut pool = dummy_command_pool(1, 0);
    let log = RefCell::new(PoolResetLog::default());
    pool.submitted.push(cb);
    pool.current_submission_commands = peak;
    reset_pool_recorded(&mut pool, &log, Err(vk::Result::ERROR_OUT_OF_HOST_MEMORY));
    for _ in 1..COOLDOWN_RESETS {
        let active = pool.free.pop().unwrap_or(cb);
        pool.submitted.push(active);
        pool.current_submission_commands = cool;
        reset_pool_recorded(&mut pool, &log, Err(vk::Result::ERROR_OUT_OF_HOST_MEMORY));
    }
    let active = pool.free.pop().unwrap_or(cb);
    pool.submitted.push(active);
    pool.current_submission_commands = cool;
    reset_pool_recorded(&mut pool, &log, Err(vk::Result::ERROR_OUT_OF_HOST_MEMORY));

    {
        let log = log.borrow();
        assert_eq!(log.created_infos.len(), 1);
        assert!(log.destroyed_pools.is_empty() && log.freed_bufs.is_empty());
        assert_eq!(log.resets, COOLDOWN_RESETS + 1);
        assert_eq!(log.trimmed_pools, vec![vk::CommandPool::from_raw(1)]);
    }
    assert_eq!(pool.raw, vk::CommandPool::from_raw(1));
    assert_eq!(pool.free, vec![cb]);
    assert!(pool.submitted.is_empty());
    assert_eq!(pool.pool_trim, PoolTrimState::Armed { peak });

    // Discard (`has_unused`) recreate failure: free unused buffers, reset, and trim fallback once.
    let mut discarded_pool = dummy_command_pool(3, 1);
    let dlog = RefCell::new(PoolResetLog::default());
    discarded_pool.discarded.push(cb);
    reset_pool_recorded(&mut discarded_pool, &dlog, Err(vk::Result::ERROR_OUT_OF_HOST_MEMORY));
    {
        let dlog = dlog.borrow();
        assert_eq!(dlog.created_infos, vec![(1, vk::CommandPoolCreateFlags::TRANSIENT)]);
        assert!(dlog.destroyed_pools.is_empty());
        assert_eq!(dlog.freed_bufs, vec![cb]);
        assert_eq!(dlog.resets, 1);
        assert_eq!(dlog.trimmed_pools, vec![vk::CommandPool::from_raw(3)]);
    }
    assert_eq!(discarded_pool.raw, vk::CommandPool::from_raw(3));
    assert!(discarded_pool.free.is_empty() && discarded_pool.discarded.is_empty() && discarded_pool.submitted.is_empty());
    assert_eq!(discarded_pool.pool_trim, PoolTrimState::Calm);

    // Subsequent steady-state reset on that same pool does not repeat trim.
    discarded_pool.submitted.push(cb);
    discarded_pool.current_submission_commands = 1;
    reset_pool_recorded(&mut discarded_pool, &dlog, Ok(vk::CommandPool::from_raw(4)));
    assert_eq!(dlog.borrow().resets, 2);
    assert_eq!(dlog.borrow().trimmed_pools.len(), 1);

    // Armed-pool discard recreate failure: frees unused buffers, resets, trims once, and keeps
    // `Armed { peak }` both after cooling down (`pipeline.rs:791`) and while staying armed (`792`).
    let mut armed_pool = dummy_command_pool(7, 1);
    let alog = RefCell::new(PoolResetLog::default());
    armed_pool.pool_trim = PoolTrimState::Armed { peak };
    armed_pool.discarded.push(cb);
    armed_pool.current_submission_commands = 1;
    reset_pool_recorded(&mut armed_pool, &alog, Err(vk::Result::ERROR_OUT_OF_HOST_MEMORY));
    {
        let alog = alog.borrow();
        assert_eq!(alog.created_infos, vec![(1, vk::CommandPoolCreateFlags::TRANSIENT)]);
        assert!(alog.destroyed_pools.is_empty());
        assert_eq!(alog.freed_bufs, vec![cb]);
        assert_eq!(alog.resets, 1);
        assert_eq!(alog.trimmed_pools, vec![vk::CommandPool::from_raw(7)]);
    }
    assert_eq!(armed_pool.raw, vk::CommandPool::from_raw(7));
    assert!(armed_pool.free.is_empty() && armed_pool.discarded.is_empty() && armed_pool.submitted.is_empty());
    assert_eq!(armed_pool.pool_trim, PoolTrimState::Armed { peak });

    armed_pool.discarded.push(cb);
    armed_pool.current_submission_commands = peak;
    reset_pool_recorded(&mut armed_pool, &alog, Err(vk::Result::ERROR_OUT_OF_HOST_MEMORY));
    assert_eq!(alog.borrow().freed_bufs, vec![cb, cb]);
    assert_eq!(alog.borrow().resets, 2);
    assert_eq!(alog.borrow().trimmed_pools, vec![vk::CommandPool::from_raw(7), vk::CommandPool::from_raw(7)]);
    assert_eq!(armed_pool.pool_trim, PoolTrimState::Armed { peak });
}

#[test]
fn command_pool_discard_recreates_and_destroys_old_pool_without_trimming() {
    use core::cell::RefCell;
    use super::pipeline::PoolTrimState;

    let mut pool = dummy_command_pool(5, 3);
    let cb = vk::CommandBuffer::from_raw(13);
    let fb = vk::Framebuffer::from_raw(23);
    let log = RefCell::new(PoolResetLog::default());

    pool.discarded.push(cb);
    pool.framebuffers.push(fb);
    reset_pool_recorded(&mut pool, &log, Ok(vk::CommandPool::from_raw(6)));

    let log = log.borrow();
    assert_eq!(log.destroyed_fbs, vec![fb]);
    assert_eq!(log.created_infos, vec![(3, vk::CommandPoolCreateFlags::TRANSIENT)]);
    assert_eq!(log.destroyed_pools, vec![vk::CommandPool::from_raw(5)]);
    assert!(log.freed_bufs.is_empty() && log.trimmed_pools.is_empty());
    assert_eq!(log.resets, 0);
    assert_eq!(pool.raw, vk::CommandPool::from_raw(6));
    assert!(pool.free.is_empty() && pool.discarded.is_empty() && pool.submitted.is_empty());
    assert_eq!(pool.pool_trim, PoolTrimState::Calm);
}
