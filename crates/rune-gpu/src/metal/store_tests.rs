#[cfg(feature = "metal-wgsl-compiler")]
use super::custom_test::clear;
use super::custom_test::{gpu, write_in_place};
use super::resource::MetalBuffer;
use super::*;

fn buffer(device: &wgpu::Device, size: u64, usage: wgpu::BufferUsages) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor { label: None, size, usage, mapped_at_creation: false })
}

fn read(device: &wgpu::Device, buffer: &wgpu::Buffer) -> Vec<u8> {
    let slice = buffer.slice(..);
    slice.map_async(wgpu::MapMode::Read, |_| {});
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    let out = slice.get_mapped_range().unwrap().to_vec();
    buffer.unmap();
    out
}

/// Spares `buffer` holds and the swaps it made.
fn swaps(buffer: &wgpu::Buffer) -> (usize, u64) { buffer.as_custom::<MetalBuffer>().unwrap().store.swaps() }

#[cfg(feature = "test-gpu-counters")]
fn live(device: &wgpu::Device) -> isize { device.get_internal_counters().hal.buffers.read() }

/// Each frame writes parts of a buffer while the last frame's copy of it is recorded but not yet
/// submitted, so every frame swaps storage: each copy still reads what was written before it,
/// and once warm a frame makes no buffers.
#[cfg(feature = "test-gpu-counters")]
#[test]
fn writes_while_the_gpu_reads_swap_storage_and_land_in_order() {
    use wgpu::BufferUsages as B;
    const WORDS: usize = 64;
    const FRAMES: usize = 24;
    let (device, queue) = gpu();
    let source = buffer(&device, (WORDS * 4) as u64, B::COPY_SRC | B::COPY_DST);
    let out = buffer(&device, (WORDS * 4 * FRAMES) as u64, B::COPY_DST | B::MAP_READ);
    let mut model = [7u32; WORDS];
    assert!(write_in_place(&source, 0, bytemuck::cast_slice(&model)));
    let (mut want, mut recorded, mut buffers) = (Vec::new(), None, 0);
    for frame in 0..FRAMES {
        if frame == 4 { buffers = live(&device); }
        // Up to more writes than the store's log remembers, over different spans.
        for k in 0..1 + frame % 11 {
            let at = (frame * 5 + k * 13) % (WORDS - 4);
            let words = [(frame * 100 + k) as u32; 4];
            model[at..at + 4].copy_from_slice(&words);
            assert!(write_in_place(&source, (at * 4) as u64, bytemuck::cast_slice(&words)));
        }
        want.extend_from_slice(&model);
        let mut encoder = device.create_command_encoder(&Default::default());
        encoder.copy_buffer_to_buffer(&source, 0, &out, (frame * WORDS * 4) as u64, (WORDS * 4) as u64);
        if let Some(last) = recorded.replace(encoder.finish()) {
            let index = queue.submit([last]);
            device.poll(wgpu::PollType::Wait { submission_index: Some(index), timeout: None }).unwrap();
        }
    }
    queue.submit(recorded);
    assert_eq!(live(&device), buffers, "warm frames made no buffers");
    let (spares, swapped) = swaps(&source);
    assert_eq!(swapped, FRAMES as u64 - 1, "each frame but the first swapped");
    assert!(spares <= 2, "{spares} spares");
    let got = read(&device, &out);
    for (frame, (got, want)) in got.chunks(WORDS * 4).zip(want.chunks(WORDS)).enumerate() {
        assert_eq!(got, bytemuck::cast_slice::<u32, u8>(want), "frame {frame}");
    }
}

/// A frame that writes the whole buffer while the GPU reads it swaps in a spare and copies
/// nothing forward, and a partial write after it still copies what it leaves: every frame reads
/// exactly what was written by then.
#[test]
fn a_partial_write_after_a_whole_one_reads_the_right_bytes() {
    use wgpu::BufferUsages as B;
    const WORDS: usize = 64;
    let (device, queue) = gpu();
    let source = buffer(&device, (WORDS * 4) as u64, B::COPY_SRC | B::COPY_DST);
    let frames: [&[(usize, usize)]; 6] = [&[(0, WORDS)], &[(0, WORDS)], &[(8, 12)], &[(0, WORDS)], &[(60, 64), (0, 2)], &[(30, 31)]];
    let out = buffer(&device, (WORDS * 4 * frames.len()) as u64, B::COPY_DST | B::MAP_READ);
    let store = &source.as_custom::<MetalBuffer>().unwrap().store;
    let (mut model, mut want, mut recorded) = ([0u32; WORDS], Vec::new(), None);
    for (frame, writes) in frames.iter().enumerate() {
        let copied = store.copied();
        for (k, &(a, b)) in writes.iter().enumerate() {
            let words = vec![(frame * 100 + k + 1) as u32; b - a];
            model[a..b].copy_from_slice(&words);
            assert!(write_in_place(&source, (a * 4) as u64, bytemuck::cast_slice(&words)));
        }
        if writes[..] == [(0, WORDS)] { assert_eq!(store.copied(), copied, "frame {frame} wrote everything, so copied nothing"); }
        want.extend_from_slice(&model);
        let mut encoder = device.create_command_encoder(&Default::default());
        encoder.copy_buffer_to_buffer(&source, 0, &out, (frame * WORDS * 4) as u64, (WORDS * 4) as u64);
        if let Some(last) = recorded.replace(encoder.finish()) {
            let index = queue.submit([last]);
            device.poll(wgpu::PollType::Wait { submission_index: Some(index), timeout: None }).unwrap();
        }
    }
    queue.submit(recorded);
    assert_eq!(swaps(&source).1, frames.len() as u64 - 1, "each frame but the first swapped");
    assert!(store.copied() > 0, "partial writes copied what they left");
    let got = read(&device, &out);
    for (frame, (got, want)) in got.chunks(WORDS * 4).zip(want.chunks(WORDS)).enumerate() {
        assert_eq!(got, bytemuck::cast_slice::<u32, u8>(want), "frame {frame}");
    }
}

#[cfg(feature = "metal-wgsl-compiler")]
const FILL: &str = "
@group(0) @binding(0) var<uniform> color: vec4<f32>;
@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    return vec4<f32>(vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u)) * 2.0 - 1.0, 0.0, 1.0);
}
@fragment fn fs() -> @location(0) vec4<f32> { return color; }
";

/// A write that swaps a buffer a pass has bound reaches the pass's later draws, though the
/// group isn't set again: the draw before it reads the old color, the one after the new.
#[cfg(feature = "metal-wgsl-compiler")]
#[test]
fn a_pass_rebinds_a_buffer_swapped_under_it() {
    let (device, queue) = gpu();
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: None, source: wgpu::ShaderSource::Wgsl(FILL.into()) });
    let groups = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: None, entries: &[wgpu::BindGroupLayoutEntry {
        binding: 0, visibility: wgpu::ShaderStages::FRAGMENT, count: None,
        ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
    }] });
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: None, bind_group_layouts: &[Some(&groups)], immediate_size: 0 });
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: None, layout: Some(&layout),
        vertex: wgpu::VertexState { module: &module, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
        fragment: Some(wgpu::FragmentState { module: &module, entry_point: Some("fs"), compilation_options: Default::default(),
            targets: &[Some(wgpu::TextureFormat::Rgba8Unorm.into())] }),
        primitive: Default::default(), depth_stencil: None, multisample: Default::default(), multiview_mask: None, cache: None,
    });
    let color = buffer(&device, 16, wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST);
    let group = device.create_bind_group(&wgpu::BindGroupDescriptor { label: None, layout: &groups,
        entries: &[wgpu::BindGroupEntry { binding: 0, resource: color.as_entire_binding() }] });
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: None, size: wgpu::Extent3d { width: 64, height: 1, depth_or_array_layers: 1 }, mip_level_count: 1, sample_count: 1,
        dimension: wgpu::TextureDimension::D2, format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC, view_formats: &[],
    });
    let view = target.create_view(&Default::default());
    assert!(write_in_place(&color, 0, bytemuck::cast_slice(&[1.0f32, 0.0, 0.0, 1.0])));
    let mut encoder = device.create_command_encoder(&Default::default());
    {
        let mut pass = clear(&mut encoder, &view);
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, &group, &[]);
        pass.set_scissor_rect(0, 0, 32, 1);
        pass.draw(0..3, 0..1);
        assert!(write_in_place(&color, 0, bytemuck::cast_slice(&[0.0f32, 0.0, 1.0, 1.0])));
        assert_eq!(swaps(&color).1, 1, "the pass held the storage, so the write swapped it");
        pass.set_scissor_rect(32, 0, 32, 1);
        pass.draw(0..3, 0..1);
    }
    let out = buffer(&device, 256, wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ);
    encoder.copy_texture_to_buffer(target.as_image_copy(), wgpu::TexelCopyBufferInfo {
        buffer: &out, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(256), rows_per_image: None },
    }, target.size());
    queue.submit([encoder.finish()]);
    let pixels = read(&device, &out);
    assert_eq!(pixels[..4], [255, 0, 0, 255], "the first draw read the old color");
    assert_eq!(pixels[32 * 4..32 * 4 + 4], [0, 0, 255, 255], "the second the new");
}

/// A queue write lands ahead of the next submit, so an encoder recorded before it and submitted
/// after reads it, as on wgpu: written in place only while nothing recorded uses the buffer.
#[test]
fn a_queue_write_reaches_an_encoder_recorded_before_it() {
    use wgpu::BufferUsages as B;
    let (device, queue) = gpu();
    let source = buffer(&device, 16, B::COPY_SRC | B::COPY_DST);
    let out = buffer(&device, 32, B::COPY_DST | B::MAP_READ);
    queue.write_buffer(&source, 0, bytemuck::cast_slice(&[1u32; 4]));
    let mut encoder = device.create_command_encoder(&Default::default());
    encoder.copy_buffer_to_buffer(&source, 0, &out, 0, 16);
    let early = encoder.finish();
    queue.write_buffer(&source, 0, bytemuck::cast_slice(&[2u32; 4]));
    let mut encoder = device.create_command_encoder(&Default::default());
    encoder.copy_buffer_to_buffer(&source, 0, &out, 16, 16);
    queue.submit([early, encoder.finish()]);
    let words: Vec<u32> = bytemuck::cast_slice(&read(&device, &out)).to_vec();
    assert_eq!(words, [[2u32; 4], [2; 4]].concat());
}

/// A queue write to a buffer only submitted work reads swaps in a spare instead of staging a copy
/// of its own, so the frame after it stays one command buffer, and the submitted work still
/// reads the old bytes.
#[test]
fn a_queue_write_behind_submitted_work_swaps_rather_than_stages() {
    use objc2_metal::{MTLCommandBuffer, MTLDevice, MTLEvent, MTLSharedEvent};
    use wgpu::BufferUsages as B;
    let (device, queue) = gpu();
    let shared = device.as_custom::<MetalDevice>().unwrap().shared.clone();
    // Holds the GPU until the end, so the first copy is still waiting when the write comes.
    let gate = shared.device.newSharedEvent().unwrap();
    let wait = shared.command_buffer().unwrap();
    wait.encodeWaitForEvent_value(ProtocolObject::<dyn MTLEvent>::from_ref(&*gate), 1);
    wait.commit();
    let source = buffer(&device, 16, B::COPY_SRC | B::COPY_DST);
    let out = buffer(&device, 32, B::COPY_DST | B::MAP_READ);
    let copy = |at| {
        let mut encoder = device.create_command_encoder(&Default::default());
        encoder.copy_buffer_to_buffer(&source, 0, &out, at, 16);
        encoder.finish()
    };
    queue.write_buffer(&source, 0, bytemuck::cast_slice(&[1u32; 4]));
    queue.submit([copy(0)]);
    let before = shared.state.lock().last;
    queue.write_buffer(&source, 0, bytemuck::cast_slice(&[2u32; 4]));
    queue.submit([copy(16)]);
    assert_eq!(shared.state.lock().last, before + 1, "no staged copy of its own");
    assert_eq!(swaps(&source).1, 1, "the write swapped storage under the waiting copy");
    gate.setSignaledValue(1);
    wait.waitUntilCompleted();
    let words: Vec<u32> = bytemuck::cast_slice(&read(&device, &out)).to_vec();
    assert_eq!(words, [[1u32; 4], [2; 4]].concat());
}

/// A mapped range holds the storage it maps: while it lives no write lands in those bytes, in
/// place or by taking the storage back as a spare, and the bytes outlive the buffer.
#[test]
#[allow(unsafe_code)]
fn a_mapped_range_keeps_its_storage_in_use() {
    use wgpu::BufferUsages as B;
    let (device, _queue) = gpu();
    let source = buffer(&device, 16, B::MAP_READ | B::COPY_DST);
    let mapped = {
        let metal = source.as_custom::<MetalBuffer>().unwrap();
        let (store, shared) = (&metal.store, &metal.shared);
        assert!(store.write_idle(shared, 0, &[1; 16]), "an unmapped idle buffer is written in place");
        let mapped = metal.get_mapped_range(0..16).unwrap();
        assert!(!store.write_idle(shared, 0, &[2; 16]), "no write in place under a mapping");
        assert!(store.write_ahead(shared, 0, &[3; 16], || true), "a write ahead swaps storage instead");
        // Holds the new storage as a recorded command would, so the next write swaps again.
        let busy = metal.raw().unwrap();
        assert!(store.write_ahead(shared, 0, &[4; 8], || true));
        assert_eq!(store.swaps().1, 2);
        drop(busy);
        // SAFETY: nothing writes the mapped bytes while they are read.
        assert_eq!(unsafe { mapped.read_slice() }, &[1; 16], "the mapped storage was never taken as a spare");
        mapped
    };
    drop(source);
    // SAFETY: as above.
    assert_eq!(unsafe { mapped.read_slice() }, &[1; 16], "the mapping keeps its storage past the buffer");
}

/// Bounds checks can't overflow: `offset + len` past `u64::MAX` is out of bounds, not wrapped
/// around to a small end.
#[test]
fn a_range_is_checked_without_overflow() {
    let (device, _queue) = gpu();
    let source = buffer(&device, 16, wgpu::BufferUsages::COPY_DST);
    let raw = source.as_custom::<MetalBuffer>().unwrap().raw().unwrap();
    assert!(raw.fits(0, 16) && raw.fits(16, 0) && raw.fits(15, 1));
    assert!(!raw.fits(0, 17) && !raw.fits(16, 1) && !raw.fits(u64::MAX, 1) && !raw.fits(u64::MAX, 0));
}

#[test]
#[should_panic(expected = "a write past the end of a buffer")]
fn a_write_whose_end_overflows_is_refused() {
    let (device, _queue) = gpu();
    let source = buffer(&device, 16, wgpu::BufferUsages::COPY_DST);
    source.as_custom::<MetalBuffer>().unwrap().raw().unwrap().write(u64::MAX, &[1]);
}

#[test]
#[should_panic(expected = "a write past the end of a buffer")]
fn a_write_ahead_whose_end_overflows_is_refused() {
    let (device, _queue) = gpu();
    let source = buffer(&device, 16, wgpu::BufferUsages::COPY_DST);
    let metal = source.as_custom::<MetalBuffer>().unwrap();
    metal.store.write_ahead(&metal.shared, u64::MAX, &[1], || true);
}

/// A write that ends exactly at the end of the buffer still lands, in place or ahead.
#[test]
fn a_write_up_to_the_end_lands() {
    let (device, queue) = gpu();
    let source = buffer(&device, 16, wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST);
    let out = buffer(&device, 16, wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ);
    queue.write_buffer(&source, 0, &[0; 16]);
    queue.write_buffer(&source, 12, &[9; 4]);
    let mut encoder = device.create_command_encoder(&Default::default());
    encoder.copy_buffer_to_buffer(&source, 0, &out, 0, 16);
    queue.submit([encoder.finish()]);
    assert_eq!(read(&device, &out), [[0u8; 12].as_slice(), &[9; 4]].concat());
}

/// What `on_submitted_work_done`'s callback saw: whether it ran, and whether it ran while the
/// test thread held `lock` (inside a write), which would deadlock a callback that blocks on it.
pub(super) struct Heard {
    pub(super) lock: std::sync::Arc<std::sync::Mutex<()>>,
    pub(super) ran: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    pub(super) reentered: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Heard {
    /// Registers a work-done callback on `queue` that takes `lock` as an app's would.
    pub(super) fn on_done(queue: &wgpu::Queue) -> Self {
        use std::sync::atomic::Ordering;
        let heard = Heard { lock: Default::default(), ran: Default::default(), reentered: Default::default() };
        let (lock, ran, reentered) = (heard.lock.clone(), heard.ran.clone(), heard.reentered.clone());
        queue.on_submitted_work_done(move || {
            // `lock()` would deadlock where the writer holds it; `try_lock` records it instead.
            if lock.try_lock().is_err() { reentered.store(true, Ordering::SeqCst); }
            ran.fetch_add(1, Ordering::SeqCst);
        });
        heard
    }

    pub(super) fn ran(&self) -> usize { self.ran.load(std::sync::atomic::Ordering::SeqCst) }

    pub(super) fn reentered(&self) -> bool { self.reentered.load(std::sync::atomic::Ordering::SeqCst) }
}

/// Waits until Metal completes every command buffer submitted so far, without retiring any.
pub(super) fn complete_unretired(shared: &Shared) {
    use objc2_metal::MTLCommandBuffer;
    for (_, cb) in shared.pending_cbs() { cb.waitUntilCompleted(); }
}

/// A queue write behind completed but unretired work reaps it to write in place, and leaves the
/// work-done callback queued: run inside the write, a callback that takes a lock the writer
/// holds would deadlock. The next poll runs it once.
#[test]
fn a_queue_write_reaps_completed_work_without_running_its_callbacks() {
    use wgpu::BufferUsages as B;
    let (device, queue) = gpu();
    let shared = device.as_custom::<MetalDevice>().unwrap().shared.clone();
    let source = buffer(&device, 16, B::COPY_SRC | B::COPY_DST);
    let out = buffer(&device, 32, B::COPY_DST | B::MAP_READ);
    queue.write_buffer(&source, 0, bytemuck::cast_slice(&[1u32; 4]));
    let mut encoder = device.create_command_encoder(&Default::default());
    encoder.copy_buffer_to_buffer(&source, 0, &out, 0, 16);
    queue.submit([encoder.finish()]);
    let heard = Heard::on_done(&queue);
    complete_unretired(&shared);
    assert!(!shared.pending_cbs().is_empty(), "the copy completed but is not yet retired");
    {
        let _held = heard.lock.lock().unwrap();
        queue.write_buffer(&source, 0, bytemuck::cast_slice(&[2u32; 4]));
        assert_eq!(heard.ran(), 0, "the write ran no callback");
    }
    assert!(shared.pending_cbs().is_empty(), "the write reaped the completed copy");
    assert_eq!(swaps(&source).1, 0, "reaped, the storage took the write in place");
    device.poll(wgpu::PollType::Poll).unwrap();
    assert_eq!(heard.ran(), 1, "the next poll ran the callback once");
    assert!(!heard.reentered());
    let mut encoder = device.create_command_encoder(&Default::default());
    encoder.copy_buffer_to_buffer(&source, 0, &out, 16, 16);
    queue.submit([encoder.finish()]);
    let words: Vec<u32> = bytemuck::cast_slice(&read(&device, &out)).to_vec();
    assert_eq!(words, [[1u32; 4], [2; 4]].concat());
    assert_eq!(heard.ran(), 1);
}

/// `Queue::submit` still runs the callbacks that retired work owes, as before.
#[test]
fn a_submit_after_a_reaping_write_runs_the_queued_callback() {
    use wgpu::BufferUsages as B;
    let (device, queue) = gpu();
    let shared = device.as_custom::<MetalDevice>().unwrap().shared.clone();
    let source = buffer(&device, 16, B::COPY_SRC | B::COPY_DST);
    let out = buffer(&device, 16, B::COPY_DST | B::MAP_READ);
    let mut encoder = device.create_command_encoder(&Default::default());
    encoder.copy_buffer_to_buffer(&source, 0, &out, 0, 16);
    queue.submit([encoder.finish()]);
    let heard = Heard::on_done(&queue);
    complete_unretired(&shared);
    queue.write_buffer(&source, 0, &[3; 16]);
    assert_eq!(heard.ran(), 0, "the write ran no callback");
    queue.submit([]);
    assert_eq!(heard.ran(), 1, "the submit ran it");
}

/// Multi-pane frames with many dirty spans (up to `LOG = 256`) replay only their disjoint
/// written bytes rather than the bounding hull or full buffer, and exceeding `LOG` falls back
/// fail-closed to a full copy while preserving exact contents.
#[test]
fn log_tracks_up_to_256_dirty_spans_before_falling_back_to_full_copy() {
    use wgpu::BufferUsages as B;
    const BYTES: u64 = 4096;
    let (device, queue) = gpu();
    let source = buffer(&device, BYTES, B::COPY_SRC | B::COPY_DST);
    let out = buffer(&device, BYTES, B::COPY_DST | B::MAP_READ);
    let store = &source.as_custom::<MetalBuffer>().unwrap().store;
    let mut model = vec![0u8; BYTES as usize];
    assert!(write_in_place(&source, 0, &model));

    // Seed one idle spare buffer (swap once while holding a copy encoder).
    let mut enc0 = device.create_command_encoder(&Default::default());
    enc0.copy_buffer_to_buffer(&source, 0, &out, 0, BYTES);
    let cb0 = enc0.finish();
    model[0..4].fill(1);
    assert!(write_in_place(&source, 0, &model[0..4]));
    let idx0 = queue.submit([cb0]);
    device.poll(wgpu::PollType::Wait { submission_index: Some(idx0), timeout: None }).unwrap();

    // Perform 20 disjoint 4-byte writes spaced 8 bytes apart, then hold current in an encoder
    // and overwrite offset 0..4: disjoint replay copies only the 19 remaining 4-byte spans
    // (76 bytes), not the 156-byte hull or the 4096-byte buffer.
    for k in 0..20usize {
        let at = k * 8;
        let bytes = [(k as u8) + 10; 4];
        model[at..at + 4].copy_from_slice(&bytes);
        assert!(write_in_place(&source, at as u64, &bytes));
    }
    let copied_before = store.copied();
    let mut enc1 = device.create_command_encoder(&Default::default());
    enc1.copy_buffer_to_buffer(&source, 0, &out, 0, BYTES);
    let cb1 = enc1.finish();
    model[0..4].fill(99);
    assert!(write_in_place(&source, 0, &model[0..4]));
    let copied_20 = store.copied() - copied_before;
    assert_eq!(copied_20, 19 * 4, "20 disjoint 4-byte spans minus 0..4 must copy exactly 76 bytes");
    let idx1 = queue.submit([cb1]);
    device.poll(wgpu::PollType::Wait { submission_index: Some(idx1), timeout: None }).unwrap();

    // Exceed LOG (LOG + 6 writes): fail-closed fallback copies the full buffer minus 0..4.
    for k in 0..(super::store::LOG + 6) {
        let at = (k * 4) % 256;
        let bytes = [(k as u8).wrapping_add(120); 4];
        model[at..at + 4].copy_from_slice(&bytes);
        assert!(write_in_place(&source, at as u64, &bytes));
    }
    let copied_before_overflow = store.copied();
    let mut enc2 = device.create_command_encoder(&Default::default());
    enc2.copy_buffer_to_buffer(&source, 0, &out, 0, BYTES);
    let cb2 = enc2.finish();
    model[0..4].fill(222);
    assert!(write_in_place(&source, 0, &model[0..4]));
    assert_eq!(store.copied() - copied_before_overflow, BYTES - 4, "overflow past LOG falls back to full copy");
    queue.submit([cb2]);
    let mut enc3 = device.create_command_encoder(&Default::default());
    enc3.copy_buffer_to_buffer(&source, 0, &out, 0, BYTES);
    queue.submit([enc3.finish()]);
    assert_eq!(read(&device, &out), model);
}

#[test]
fn disjoint_copy_plan_replays_only_opposite_end_writes_not_hull() {
    use super::store::plan_missed_copies;
    use std::collections::VecDeque;

    const SIZE: u64 = 655_360;
    let mut log = VecDeque::new();
    log.push_back((1, 0..SIZE));
    log.push_back((2, 12_800..12_928));
    log.push_back((3, 614_400..614_528));

    // Incoming write overwrites the first 128 B range -> only the second 128 B range copies.
    let plan = plan_missed_copies(&log, 3, 1, SIZE, 12_800..12_928);
    assert_eq!(plan.as_slice(), &[(614_400, 614_528)]);

    // Incoming write lands at an unrelated middle offset -> both 128 B ranges copy (256 B total).
    let plan = plan_missed_copies(&log, 3, 1, SIZE, 300_000..300_128);
    assert_eq!(plan.as_slice(), &[(12_800, 12_928), (614_400, 614_528)]);

    // Caught-up spare (held == writes) copies nothing.
    let plan = plan_missed_copies(&log, 3, 3, SIZE, 0..128);
    assert_eq!(plan.as_slice(), &[]);
}

#[test]
fn disjoint_copy_plan_coalesces_overlapping_and_adjacent_and_clips_incoming() {
    use super::store::plan_missed_copies;
    use std::collections::VecDeque;

    const SIZE: u64 = 4096;
    let mut log = VecDeque::new();
    log.push_back((2, 150..250));
    log.push_back((3, 100..200));
    log.push_back((4, 250..300)); // directly adjacent to 150..250
    log.push_back((5, 10..20)); // unsorted earlier span
    log.push_back((6, 50..50)); // empty write ignored

    // Unclipped (empty incoming write): coalesces to [(10, 20), (100, 300)].
    let plan = plan_missed_copies(&log, 6, 1, SIZE, 50..50);
    assert_eq!(plan.as_slice(), &[(10, 20), (100, 300)]);

    // Incoming write splits the middle of (100, 300).
    let plan = plan_missed_copies(&log, 6, 1, SIZE, 180..220);
    assert_eq!(plan.as_slice(), &[(10, 20), (100, 180), (220, 300)]);

    // Incoming write bridges across both spans.
    let plan = plan_missed_copies(&log, 6, 1, SIZE, 15..150);
    assert_eq!(plan.as_slice(), &[(10, 15), (150, 300)]);

    // Incoming write covers everything missed -> zero copies.
    let plan = plan_missed_copies(&log, 6, 1, SIZE, 0..400);
    assert_eq!(plan.as_slice(), &[]);
}

#[test]
fn disjoint_copy_plan_handles_exact_log_capacity_split_and_overflow() {
    use super::store::{LOG, plan_missed_copies};
    use std::collections::VecDeque;

    const SIZE: u64 = 65_536;
    let mut log = VecDeque::with_capacity(LOG);
    for k in 0..LOG {
        let start = (k as u64) * 16;
        log.push_back((k as u64 + 1, start..start + 8));
    }

    // Exact LOG disjoint spans + incoming write splitting the first span -> LOG + 1 spans.
    let plan = plan_missed_copies(&log, LOG as u64, 0, SIZE, 2..4);
    assert_eq!(plan.as_slice().len(), LOG + 1);
    assert_eq!(plan.as_slice()[0], (0, 2));
    assert_eq!(plan.as_slice()[1], (4, 8));
    assert_eq!(plan.as_slice()[LOG], (((LOG - 1) as u64) * 16, ((LOG - 1) as u64) * 16 + 8));

    // Exact LOG disjoint spans + incoming write splitting the last span -> LOG + 1 spans.
    let last_start = ((LOG - 1) as u64) * 16;
    let plan = plan_missed_copies(&log, LOG as u64, 0, SIZE, last_start + 2..last_start + 4);
    assert_eq!(plan.as_slice().len(), LOG + 1);
    assert_eq!(plan.as_slice()[LOG - 1], (last_start, last_start + 2));
    assert_eq!(plan.as_slice()[LOG], (last_start + 4, last_start + 8));

    // Wrap by 1 entry past held -> fail-closed full copy clipped by incoming write.
    log.pop_front();
    log.push_back((LOG as u64 + 1, 0..8));
    let plan = plan_missed_copies(&log, LOG as u64 + 1, 0, SIZE, 100..200);
    assert_eq!(plan.as_slice(), &[(0, 100), (200, SIZE)]);

    // Fresh spare (held == u64::MAX) copies full buffer minus incoming write, or nothing on full overwrite.
    let plan = plan_missed_copies(&log, LOG as u64 + 1, u64::MAX, SIZE, 100..200);
    assert_eq!(plan.as_slice(), &[(0, 100), (200, SIZE)]);
    let plan = plan_missed_copies(&log, LOG as u64 + 1, u64::MAX, SIZE, 0..SIZE);
    assert_eq!(plan.as_slice(), &[]);
}

/// Two small 128 B updates at opposite ends of a 512 KiB buffer replay only the disjoint written
/// spans (<= 256 B, not the 500 KiB convex hull) across both double- and triple-buffered slot
/// rotations, with bit-identical GPU readback on every frame.
#[test]
fn opposite_end_writes_copy_only_disjoint_bytes_across_double_and_triple_buffering() {
    use std::collections::VecDeque;
    use wgpu::BufferUsages as B;

    const SIZE: usize = 512 * 1024;
    const SPAN: usize = 128;
    const LO: usize = 0;
    const HI: usize = 500_000;
    const MID: usize = 250_000;
    const FRAMES: usize = 6;

    let (device, queue) = gpu();
    for depth in [1usize, 2usize] {
        let source = buffer(&device, SIZE as u64, B::COPY_SRC | B::COPY_DST);
        let out = buffer(&device, (SIZE * FRAMES) as u64, B::COPY_DST | B::MAP_READ);
        let store = &source.as_custom::<MetalBuffer>().unwrap().store;

        let mut model: Vec<u8> = (0..SIZE).map(|i| ((i / 128).wrapping_mul(31) ^ i) as u8).collect();
        assert!(write_in_place(&source, 0, &model));

        let mut in_flight: VecDeque<wgpu::CommandBuffer> = VecDeque::new();
        let mut expected: Vec<Vec<u8>> = Vec::with_capacity(FRAMES);
        for frame in 0..FRAMES {
            let copied_before = store.copied();
            if frame == FRAMES - 1 {
                // Unrelated third 128 B write forces replaying both missed opposite-end spans.
                let mid = [(frame as u8).wrapping_mul(17) ^ 0x5A; SPAN];
                model[MID..MID + SPAN].copy_from_slice(&mid);
                assert!(write_in_place(&source, MID as u64, &mid));
            } else {
                let lo = [(frame as u8).wrapping_mul(13) + 1; SPAN];
                let hi = [(frame as u8).wrapping_mul(29) + 2; SPAN];
                model[LO..LO + SPAN].copy_from_slice(&lo);
                assert!(write_in_place(&source, LO as u64, &lo));
                model[HI..HI + SPAN].copy_from_slice(&hi);
                assert!(write_in_place(&source, HI as u64, &hi));
            }
            let copied_delta = store.copied() - copied_before;
            if frame > depth {
                let limit = if frame == FRAMES - 1 { (SPAN * 2) as u64 } else { SPAN as u64 };
                assert_eq!(
                    copied_delta, limit,
                    "depth {depth} frame {frame}: expected {limit} disjoint bytes copied, got {copied_delta}"
                );
            }
            expected.push(model.clone());

            let mut enc = device.create_command_encoder(&Default::default());
            enc.copy_buffer_to_buffer(&source, 0, &out, (frame * SIZE) as u64, SIZE as u64);
            in_flight.push_back(enc.finish());
            if in_flight.len() > depth {
                let oldest = in_flight.pop_front().expect("in-flight command buffer");
                let idx = queue.submit([oldest]);
                device.poll(wgpu::PollType::Wait { submission_index: Some(idx), timeout: None }).unwrap();
            }
        }
        assert_eq!(swaps(&source).0, depth, "depth {depth} retains {depth} warm spare(s)");
        queue.submit(in_flight);
        let got = read(&device, &out);
        for (frame, want) in expected.iter().enumerate() {
            let slice = &got[frame * SIZE..(frame + 1) * SIZE];
            assert_eq!(slice, want.as_slice(), "depth {depth} frame {frame} bytes must match");
        }
    }
}

/// Idle buffer spares stay warm within `SPARE_IDLE_COOLDOWN` (avoiding thrashing on
/// intermittent updates) and are released back to Metal once the cooldown elapses or on a full
/// `PollType::wait_indefinitely()` drain.
#[test]
fn idle_spares_trim_after_cooldown_and_reclaim_metal_buffers() {
    use wgpu::BufferUsages as B;
    let (device, queue) = gpu();
    let shared = device.as_custom::<MetalDevice>().unwrap().shared.clone();
    let source = buffer(&device, 4096, B::COPY_SRC | B::COPY_DST);
    let out = buffer(&device, 4096, B::COPY_DST | B::MAP_READ);
    let initial = vec![0xABu8; 4096];
    assert!(write_in_place(&source, 0, &initial));

    // Hold `current` in an encoder so a write allocates one spare.
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_buffer_to_buffer(&source, 0, &out, 0, 4096);
    let cb = enc.finish();
    let updated = vec![0xCDu8; 4096];
    assert!(write_in_place(&source, 0, &updated));
    assert_eq!(swaps(&source).0, 1, "one spare retained after swap");

    // Waiting on a specific submission and polling within SPARE_IDLE_COOLDOWN keeps the spare warm.
    let idx = queue.submit([cb]);
    device.poll(wgpu::PollType::Wait { submission_index: Some(idx), timeout: None }).unwrap();
    for _ in 0..8 {
        device.poll(wgpu::PollType::Poll).unwrap();
    }
    assert_eq!(swaps(&source).0, 1, "spare stays warm before cooldown elapses");

    #[cfg(feature = "test-gpu-counters")]
    let live_with_spare = live(&device);

    // Advancing past `SPARE_IDLE_COOLDOWN` trims the idle spare and frees its Metal buffer.
    shared.trim_spares_at(std::time::Instant::now() + super::store::SPARE_IDLE_COOLDOWN, false);
    assert_eq!(swaps(&source).0, 0, "idle spare must be trimmed after cooldown");
    #[cfg(feature = "test-gpu-counters")]
    assert_eq!(live(&device), live_with_spare - 1, "trimmed spare released its Metal buffer");

    // Re-seed a spare and verify full-drain `PollType::wait_indefinitely()` trims immediately.
    let mut enc2 = device.create_command_encoder(&Default::default());
    enc2.copy_buffer_to_buffer(&source, 0, &out, 0, 4096);
    let cb2 = enc2.finish();
    let latest = vec![0xEFu8; 4096];
    assert!(write_in_place(&source, 0, &latest));
    assert_eq!(swaps(&source).0, 1, "spare re-allocated for second swap");
    queue.submit([cb2]);
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    assert_eq!(swaps(&source).0, 0, "full Wait drain trims idle spare immediately");

    // Subsequent writes and copies still land intact.
    let mut enc3 = device.create_command_encoder(&Default::default());
    enc3.copy_buffer_to_buffer(&source, 0, &out, 0, 4096);
    queue.submit([enc3.finish()]);
    assert_eq!(read(&device, &out), latest);
}

/// `Shared::trim_spare_stores` eagerly drops completed idle spare `MTLBuffer`s at rest without
/// waiting for `SPARE_IDLE_COOLDOWN`, while preserving any spare still referenced by an in-flight
/// command buffer until that work completes.
#[test]
fn trim_spare_stores_drops_idle_spares_immediately_and_preserves_in_flight() {
    use wgpu::BufferUsages as B;
    let (device, queue) = gpu();
    let shared = device.as_custom::<MetalDevice>().unwrap().shared.clone();
    let source = buffer(&device, 4096, B::COPY_SRC | B::COPY_DST);
    let out = buffer(&device, 4096, B::COPY_DST | B::MAP_READ);
    assert!(write_in_place(&source, 0, &vec![0x11u8; 4096]));

    // Hold `current` in an unsubmitted command buffer so a swap pushes one in-flight spare.
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_buffer_to_buffer(&source, 0, &out, 0, 4096);
    let cb = enc.finish();
    let updated = vec![0x22u8; 4096];
    assert!(write_in_place(&source, 0, &updated));
    assert_eq!(swaps(&source).0, 1);

    // While the spare is still held by `cb`, eager rest trim must keep it alive.
    shared.trim_spare_stores();
    assert_eq!(swaps(&source).0, 1, "in-flight spare must stay alive");

    // Once `cb` completes, `trim_spare_stores` drops the idle spare immediately without waiting
    // for `SPARE_IDLE_COOLDOWN`.
    let idx = queue.submit([cb]);
    device
        .poll(wgpu::PollType::Wait { submission_index: Some(idx), timeout: None })
        .unwrap();
    assert_eq!(swaps(&source).0, 1, "completed spare still warm before rest trim");
    shared.trim_spare_stores();
    assert_eq!(swaps(&source).0, 0, "trim_spare_stores must drop completed spare immediately");
}
