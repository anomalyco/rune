use core::num::NonZeroU32;
use core::ops::Range;
use std::sync::Arc;

use crate::error_hub::ErrorHub;
use crate::types::{
    BufferAddress, DynamicOffset, ErrorFilter, Features, IndexFormat, Limits, TextureFormat,
};

use super::{
    BundleState, BundleTarget, OwnedSlice, Recorder, RenderBundle, RenderBundleDepthStencil,
    RenderBundleDescriptor, RenderBundleEncoder, RenderBundleEncoderDescriptor, replay_bundles,
    validate_encoder_descriptor,
};

#[derive(Clone, Debug, PartialEq, Eq)]
struct Handle(u32, Arc<()>);

impl Handle {
    fn new(id: u32) -> (Self, std::sync::Weak<()>) {
        let arc = Arc::new(());
        let weak = Arc::downgrade(&arc);
        (Self(id, arc), weak)
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Event {
    Pipeline(u32),
    BindGroup(u32, Option<u32>, Vec<DynamicOffset>),
    VertexBuffer(u32, u32, BufferAddress, BufferAddress),
    IndexBuffer(u32, BufferAddress, BufferAddress, IndexFormat),
    Immediates(u32, Vec<u8>),
    Draw(Range<u32>, Range<u32>),
    DrawIndexed(Range<u32>, i32, Range<u32>),
    DrawIndirect(u32, BufferAddress),
    DrawIndexedIndirect(u32, BufferAddress),
    PushDebug(String),
    PopDebug,
    Marker(String),
    Reset,
    Error(String),
}

#[derive(Default)]
struct MockPass {
    events: Vec<Event>,
}

impl BundleTarget for MockPass {
    type Pipeline = Handle;
    type BindGroup = Handle;
    type Buffer = Handle;

    fn set_pipeline(&mut self, pipeline: &Handle) {
        self.events.push(Event::Pipeline(pipeline.0));
    }

    fn set_bind_group(&mut self, index: u32, group: Option<&Handle>, offsets: &[DynamicOffset]) {
        self.events.push(Event::BindGroup(
            index,
            group.map(|g| g.0),
            offsets.to_vec(),
        ));
    }

    fn set_vertex_buffer(&mut self, slot: u32, s: &OwnedSlice<Handle>) {
        self.events
            .push(Event::VertexBuffer(slot, s.buffer.0, s.offset, s.size));
    }

    fn set_index_buffer(&mut self, s: &OwnedSlice<Handle>, format: IndexFormat) {
        self.events
            .push(Event::IndexBuffer(s.buffer.0, s.offset, s.size, format));
    }

    fn set_immediates(&mut self, offset: u32, data: &[u8]) {
        self.events.push(Event::Immediates(offset, data.to_vec()));
    }

    fn draw(&mut self, vertices: Range<u32>, instances: Range<u32>) {
        self.events.push(Event::Draw(vertices, instances));
    }

    fn draw_indexed(&mut self, indices: Range<u32>, base_vertex: i32, instances: Range<u32>) {
        self.events
            .push(Event::DrawIndexed(indices, base_vertex, instances));
    }

    fn draw_indirect(&mut self, buffer: &Handle, offset: BufferAddress) {
        self.events.push(Event::DrawIndirect(buffer.0, offset));
    }

    fn draw_indexed_indirect(&mut self, buffer: &Handle, offset: BufferAddress) {
        self.events
            .push(Event::DrawIndexedIndirect(buffer.0, offset));
    }

    fn push_debug_group(&mut self, label: &str) {
        self.events.push(Event::PushDebug(label.to_owned()));
    }

    fn pop_debug_group(&mut self) {
        self.events.push(Event::PopDebug);
    }

    fn insert_debug_marker(&mut self, label: &str) {
        self.events.push(Event::Marker(label.to_owned()));
    }

    fn reset_bundle_state(&mut self) {
        self.events.push(Event::Reset);
    }

    fn report_validation(&mut self, message: String) {
        self.events.push(Event::Error(message));
    }
}

fn valid_desc() -> RenderBundleEncoderDescriptor<'static> {
    RenderBundleEncoderDescriptor {
        label: Some("test-bundle"),
        color_formats: &[Some(TextureFormat::Rgba8Unorm)],
        depth_stencil: None,
        sample_count: 1,
        multiview: None,
    }
}

fn new_recorder(
    desc: &RenderBundleEncoderDescriptor<'_>,
    features: Features,
    hub: Option<Arc<ErrorHub>>,
) -> Recorder<Handle, Handle, Handle> {
    Recorder::new(desc, features, &Limits::default(), hub)
}

#[test]
fn replays_all_commands_in_order_and_retains_handles() {
    let hub = ErrorHub::new();
    let scope = hub.push_error_scope(ErrorFilter::Validation);
    let mut rec = new_recorder(&valid_desc(), Features::empty(), Some(Arc::clone(&hub)));

    let (pipe, pipe_weak) = Handle::new(1);
    let (bg, bg_weak) = Handle::new(2);
    let (vb, vb_weak) = Handle::new(3);
    let (ib, ib_weak) = Handle::new(4);
    let (ind, ind_weak) = Handle::new(5);

    rec.push_debug_group("outer");
    rec.set_pipeline(pipe);
    rec.set_bind_group(0, Some(bg), &[64, 128]);
    rec.set_bind_group(1, None, &[]);
    rec.set_vertex_buffer(0, vb.clone(), 16, 48);
    rec.set_vertex_buffer(1, vb, 0, 0);
    rec.set_immediates(0, &[1, 2, 3, 4]);
    rec.set_immediates(4, &[5, 6, 7, 8, 9, 10, 11, 12]);
    rec.insert_debug_marker("pre-draw");
    rec.draw(0..6, 0..2);
    rec.set_index_buffer(ib, 8, 24, IndexFormat::Uint16);
    rec.draw_indexed(3..9, -1, 1..4);
    rec.draw_indirect(ind.clone(), 32);
    rec.draw_indexed_indirect(ind, 64);
    rec.pop_debug_group();

    let bundle = rec.finish(&RenderBundleDescriptor {
        label: Some("done"),
    });
    assert!(rune_core::task::block_on(scope.pop()).is_none());

    assert!(pipe_weak.upgrade().is_some());
    assert!(bg_weak.upgrade().is_some());
    assert!(vb_weak.upgrade().is_some());
    assert!(ib_weak.upgrade().is_some());
    assert!(ind_weak.upgrade().is_some());

    let mut pass = MockPass::default();
    replay_bundles(&mut pass, [&bundle]);
    let expected = vec![
        Event::Reset,
        Event::PushDebug("outer".into()),
        Event::Pipeline(1),
        Event::BindGroup(0, Some(2), vec![64, 128]),
        Event::BindGroup(1, None, vec![]),
        Event::VertexBuffer(0, 3, 16, 48),
        Event::VertexBuffer(1, 3, 0, 0),
        Event::Immediates(0, vec![1, 2, 3, 4]),
        Event::Immediates(4, vec![5, 6, 7, 8, 9, 10, 11, 12]),
        Event::Marker("pre-draw".into()),
        Event::Draw(0..6, 0..2),
        Event::IndexBuffer(4, 8, 24, IndexFormat::Uint16),
        Event::DrawIndexed(3..9, -1, 1..4),
        Event::DrawIndirect(5, 32),
        Event::DrawIndexedIndirect(5, 64),
        Event::PopDebug,
        Event::Reset,
    ];
    assert_eq!(pass.events, expected);

    let mut second = MockPass::default();
    replay_bundles(&mut second, [&bundle]);
    assert_eq!(second.events, expected);

    drop(bundle);
    assert!(pipe_weak.upgrade().is_none());
    assert!(bg_weak.upgrade().is_none());
    assert!(vb_weak.upgrade().is_none());
    assert!(ib_weak.upgrade().is_none());
    assert!(ind_weak.upgrade().is_none());
}

#[test]
fn empty_list_and_multiple_bundles_isolate_state_without_redundant_resets() {
    let mut pass = MockPass::default();
    let none: [&BundleState<Handle, Handle, Handle>; 0] = [];
    replay_bundles(&mut pass, none);
    assert!(pass.events.is_empty());

    let empty = new_recorder(&valid_desc(), Features::empty(), None)
        .finish(&RenderBundleDescriptor::default());

    let (p1, _) = Handle::new(10);
    let mut r1 = new_recorder(&valid_desc(), Features::empty(), None);
    r1.set_pipeline(p1);
    r1.draw(0..3, 0..1);
    let b1 = r1.finish(&RenderBundleDescriptor { label: None });

    let (p2, _) = Handle::new(20);
    let mut r2 = new_recorder(&valid_desc(), Features::empty(), None);
    r2.set_pipeline(p2);
    r2.draw(0..6, 0..1);
    let b2 = r2.finish(&RenderBundleDescriptor { label: None });

    replay_bundles(&mut pass, [&b1, &empty, &b2]);
    assert_eq!(
        pass.events,
        vec![
            Event::Reset,
            Event::Pipeline(10),
            Event::Draw(0..3, 0..1),
            Event::Reset,
            Event::Pipeline(20),
            Event::Draw(0..6, 0..1),
            Event::Reset,
        ]
    );

    let mut only_empty = MockPass::default();
    replay_bundles(&mut only_empty, [&empty]);
    assert_eq!(only_empty.events, vec![Event::Reset]);
}

#[test]
fn descriptor_validation_accepts_valid_and_rejects_invalid_configs() {
    let limits = Limits::default();
    for sample_count in [1, 2, 4, 8] {
        let desc = RenderBundleEncoderDescriptor {
            sample_count,
            ..valid_desc()
        };
        assert!(validate_encoder_descriptor(&desc, Features::empty(), &limits).is_ok());
    }
    let sparse_desc = RenderBundleEncoderDescriptor {
        label: None,
        color_formats: &[None, Some(TextureFormat::Bgra8UnormSrgb)],
        depth_stencil: Some(RenderBundleDepthStencil {
            format: TextureFormat::Depth24PlusStencil8,
            depth_read_only: true,
            stencil_read_only: false,
        }),
        sample_count: 4,
        multiview: NonZeroU32::new(2),
    };
    assert!(validate_encoder_descriptor(&sparse_desc, Features::MULTIVIEW, &limits).is_ok());

    let depth_only = RenderBundleEncoderDescriptor {
        color_formats: &[],
        depth_stencil: Some(RenderBundleDepthStencil {
            format: TextureFormat::Depth32Float,
            depth_read_only: false,
            stencil_read_only: true,
        }),
        sample_count: 1,
        ..Default::default()
    };
    assert!(validate_encoder_descriptor(&depth_only, Features::empty(), &limits).is_ok());

    let nine = [Some(TextureFormat::Rgba8Unorm); 9];
    let bad_cases = [
        RenderBundleEncoderDescriptor {
            sample_count: 0,
            ..valid_desc()
        },
        RenderBundleEncoderDescriptor {
            sample_count: 3,
            ..valid_desc()
        },
        RenderBundleEncoderDescriptor {
            color_formats: &[None],
            depth_stencil: None,
            sample_count: 1,
            ..Default::default()
        },
        RenderBundleEncoderDescriptor {
            color_formats: &[Some(TextureFormat::Depth32Float)],
            ..valid_desc()
        },
        RenderBundleEncoderDescriptor {
            depth_stencil: Some(RenderBundleDepthStencil {
                format: TextureFormat::Rgba8Unorm,
                depth_read_only: false,
                stencil_read_only: false,
            }),
            ..valid_desc()
        },
        RenderBundleEncoderDescriptor {
            multiview: NonZeroU32::new(2),
            ..valid_desc()
        },
        RenderBundleEncoderDescriptor {
            color_formats: &nine,
            ..valid_desc()
        },
    ];
    for desc in &bad_cases {
        assert!(validate_encoder_descriptor(desc, Features::empty(), &limits).is_err());
    }

    let five = [Some(TextureFormat::Rgba8Unorm); 5];
    let mut tight = Limits::default();
    tight.max_color_attachments = 4;
    let over_limit = RenderBundleEncoderDescriptor {
        color_formats: &five,
        ..valid_desc()
    };
    assert!(validate_encoder_descriptor(&over_limit, Features::empty(), &tight).is_err());
}

#[test]
fn validation_errors_report_once_and_skip_replay() {
    let hub = ErrorHub::new();

    // Invalid descriptor reports once on creation, not again on finish.
    let create_scope = hub.push_error_scope(ErrorFilter::Validation);
    let rec = new_recorder(
        &RenderBundleEncoderDescriptor::default(),
        Features::empty(),
        Some(Arc::clone(&hub)),
    );
    assert!(rune_core::task::block_on(create_scope.pop()).is_some());

    let finish_scope = hub.push_error_scope(ErrorFilter::Validation);
    let invalid_desc_bundle = rec.finish(&RenderBundleDescriptor { label: None });
    assert!(rune_core::task::block_on(finish_scope.pop()).is_none());

    let (pipe, _) = Handle::new(1);
    let (buf, _) = Handle::new(2);

    // Draw without pipeline reports on finish and ignores subsequent commands.
    let scope = hub.push_error_scope(ErrorFilter::Validation);
    let mut rec = new_recorder(&valid_desc(), Features::empty(), Some(Arc::clone(&hub)));
    rec.draw(0..3, 0..1);
    rec.set_pipeline(pipe.clone());
    rec.draw(0..3, 0..1);
    let b_no_pipe = rec.finish(&RenderBundleDescriptor {
        label: Some("no-pipe"),
    });
    assert!(rune_core::task::block_on(scope.pop()).is_some());

    // Indirect draw without pipeline, indexed draws without index buffer, bad immediates, debug mismatch.
    let mut r_ind = new_recorder(&valid_desc(), Features::empty(), None);
    r_ind.draw_indirect(buf.clone(), 0);
    assert!(matches!(
        r_ind.finish(&RenderBundleDescriptor::default()),
        BundleState::Invalid(_)
    ));

    let scope = hub.push_error_scope(ErrorFilter::Validation);
    let mut r_idx = new_recorder(&valid_desc(), Features::empty(), Some(Arc::clone(&hub)));
    r_idx.set_pipeline(pipe.clone());
    r_idx.draw_indexed(0..3, 0, 0..1);
    let b_no_idx = r_idx.finish(&RenderBundleDescriptor { label: None });
    assert!(rune_core::task::block_on(scope.pop()).is_some());

    let mut r_idx_ind = new_recorder(&valid_desc(), Features::empty(), None);
    r_idx_ind.set_pipeline(pipe);
    r_idx_ind.draw_indexed_indirect(buf, 0);
    assert!(matches!(
        r_idx_ind.finish(&RenderBundleDescriptor::default()),
        BundleState::Invalid(_)
    ));

    for (offset, data) in [
        (2u32, &[0u8; 4][..]),
        (0, &[0u8; 3][..]),
        (u32::MAX - 3, &[0u8; 4][..]),
    ] {
        let mut r = new_recorder(&valid_desc(), Features::empty(), None);
        r.set_immediates(offset, data);
        assert!(matches!(
            r.finish(&RenderBundleDescriptor::default()),
            BundleState::Invalid(_)
        ));
    }

    let mut r_pop = new_recorder(&valid_desc(), Features::empty(), None);
    r_pop.pop_debug_group();
    assert!(matches!(
        r_pop.finish(&RenderBundleDescriptor::default()),
        BundleState::Invalid(_)
    ));

    let mut r_open = new_recorder(&valid_desc(), Features::empty(), None);
    r_open.push_debug_group("unclosed");
    assert!(matches!(
        r_open.finish(&RenderBundleDescriptor::default()),
        BundleState::Invalid(_)
    ));

    let mut pass = MockPass::default();
    replay_bundles(&mut pass, [&invalid_desc_bundle, &b_no_pipe, &b_no_idx]);
    assert_eq!(pass.events.len(), 4);
    assert_eq!(pass.events[0], Event::Reset);
    assert!(matches!(pass.events[1], Event::Error(_)));
    assert!(matches!(pass.events[2], Event::Error(_)));
    assert!(matches!(pass.events[3], Event::Error(_)));
}

#[test]
fn descriptor_and_bundle_traits() {
    fn assert_desc<
        T: Clone + core::fmt::Debug + Default + PartialEq + Eq + core::hash::Hash + Send + Sync,
    >() {
    }
    assert_desc::<RenderBundleDescriptor<'_>>();
    assert_desc::<RenderBundleEncoderDescriptor<'_>>();

    fn assert_ds<
        T: Clone + Copy + core::fmt::Debug + PartialEq + Eq + core::hash::Hash + Send + Sync,
    >() {
    }
    assert_ds::<RenderBundleDepthStencil>();

    fn assert_bundle<T: Clone + core::fmt::Debug + PartialEq + Eq + core::hash::Hash>() {}
    assert_bundle::<RenderBundle>();

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<RenderBundle>();
    }
}

#[allow(dead_code)]
fn assert_public_facade_api_compiles(
    device: &crate::Device,
    pipeline: &crate::RenderPipeline,
    bind_group: &crate::BindGroup,
    vertex_buf: &crate::Buffer,
    index_buf: &crate::Buffer,
    indirect_buf: &crate::Buffer,
    pass: &mut crate::RenderPass<'_>,
) {
    let mut encoder: RenderBundleEncoder<'_> =
        device.create_render_bundle_encoder(&RenderBundleEncoderDescriptor {
            label: Some("facade"),
            color_formats: &[Some(TextureFormat::Bgra8UnormSrgb)],
            depth_stencil: None,
            sample_count: 1,
            multiview: None,
        });
    assert!(!format!("{encoder:?}").is_empty());
    encoder.push_debug_group("g");
    encoder.set_pipeline(pipeline);
    encoder.set_bind_group(0, bind_group, &[]);
    encoder.set_bind_group(1, Some(bind_group), &[0]);
    encoder.set_bind_group(2, None, &[]);
    encoder.set_vertex_buffer(0, vertex_buf.slice(..));
    encoder.set_index_buffer(index_buf.slice(0..16), IndexFormat::Uint32);
    encoder.set_immediates(0, &[0u8; 4]);
    encoder.insert_debug_marker("m");
    encoder.draw(0..3, 0..1);
    encoder.draw_indexed(0..3, 0, 0..1);
    encoder.draw_indirect(indirect_buf, 0);
    encoder.draw_indexed_indirect(indirect_buf, 0);
    encoder.pop_debug_group();
    let bundle: RenderBundle = encoder.finish(&RenderBundleDescriptor { label: None });
    let cloned = bundle.clone();
    assert_eq!(bundle, cloned);
    assert!(!format!("{bundle:?}").is_empty());
    let other = device
        .create_render_bundle_encoder(&RenderBundleEncoderDescriptor {
            color_formats: &[Some(TextureFormat::Rgba8Unorm)],
            sample_count: 1,
            ..Default::default()
        })
        .finish(&RenderBundleDescriptor::default());
    assert_ne!(bundle, other);
    pass.execute_bundles([&bundle, &cloned, &other]);
    pass.execute_bundles(core::iter::empty());
    pass.execute_bundles([]);
}
