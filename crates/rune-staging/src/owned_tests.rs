use super::*;
use std::cell::RefCell;
use std::rc::Rc;

struct FakeHandle {
    id: u32,
    destroyed: Rc<RefCell<Vec<u32>>>,
}

impl FakeHandle {
    fn destroy(self) {
        self.destroyed.borrow_mut().push(self.id);
    }
}

struct FakeOwned {
    inner: Option<FakeHandle>,
    reg: Rc<RefCell<DeferRegistry<FakeHandle>>>,
}

impl FakeOwned {
    fn new(id: u32, destroyed: Rc<RefCell<Vec<u32>>>, reg: Rc<RefCell<DeferRegistry<FakeHandle>>>) -> Self {
        Self { inner: Some(FakeHandle { id, destroyed }), reg }
    }

    fn into_inner(mut self) -> FakeHandle {
        self.inner.take().expect("already consumed")
    }
}

impl Drop for FakeOwned {
    fn drop(&mut self) {
        if let Some(handle) = self.inner.take() {
            let immediate = self.reg.borrow_mut().retire(handle);
            if let Some(h) = immediate {
                h.destroy();
            }
        }
    }
}

#[test]
fn owned_wrappers_match_raw_wgpu_handle_sizes() {
    assert_eq!(std::mem::size_of::<OwnedTexture>(), std::mem::size_of::<wgpu::Texture>());
    assert_eq!(std::mem::size_of::<OwnedBuffer>(), std::mem::size_of::<wgpu::Buffer>());
}

#[test]
fn immediate_retirement_with_zero_active_encoders() {
    let destroyed = Rc::new(RefCell::new(Vec::new()));
    let reg = Rc::new(RefCell::new(DeferRegistry::<FakeHandle>::default()));

    {
        let _a = FakeOwned::new(1, Rc::clone(&destroyed), Rc::clone(&reg));
        let _b = FakeOwned::new(2, Rc::clone(&destroyed), Rc::clone(&reg));
        assert!(destroyed.borrow().is_empty());
    }

    assert_eq!(*destroyed.borrow(), vec![2, 1]);
    assert_eq!(reg.borrow().active_encoders(), 0);
    assert_eq!(reg.borrow().retired_len(), 0);
}

#[test]
fn into_inner_suppresses_retirement() {
    let destroyed = Rc::new(RefCell::new(Vec::new()));
    let reg = Rc::new(RefCell::new(DeferRegistry::<FakeHandle>::default()));

    let owned = FakeOwned::new(7, Rc::clone(&destroyed), Rc::clone(&reg));
    let raw = owned.into_inner();
    assert_eq!(raw.id, 7);
    assert!(destroyed.borrow().is_empty());
    assert_eq!(reg.borrow().retired_len(), 0);
    drop(raw);
    assert!(destroyed.borrow().is_empty());
}

#[test]
fn deferred_retirement_flushes_synchronously_after_submit_and_ignores_late_callback() {
    let destroyed = Rc::new(RefCell::new(Vec::new()));
    let reg = Rc::new(RefCell::new(DeferRegistry::<FakeHandle>::default()));

    let tok1 = reg.borrow_mut().begin_encoder();
    let tok2 = reg.borrow_mut().begin_encoder();
    assert_eq!(reg.borrow().active_encoders(), 2);

    drop(FakeOwned::new(10, Rc::clone(&destroyed), Rc::clone(&reg)));
    drop(FakeOwned::new(11, Rc::clone(&destroyed), Rc::clone(&reg)));
    assert!(destroyed.borrow().is_empty(), "must not destroy while encoder is open");
    assert_eq!(reg.borrow().retired_len(), 2);

    // Synchronous flush right after `Queue::submit`.
    let flushed = reg.borrow_mut().flush_after_submit();
    for h in flushed {
        h.destroy();
    }
    assert_eq!(*destroyed.borrow(), vec![10, 11]);
    assert_eq!(reg.borrow().active_encoders(), 0);
    assert_eq!(reg.borrow().retired_len(), 0);

    // Late `on_submitted_work_done` callbacks / guard drops from the same frame are clean no-ops.
    assert!(reg.borrow_mut().end_encoder(&tok1).is_empty());
    assert!(reg.borrow_mut().end_encoder(&tok2).is_empty());
    assert_eq!(reg.borrow().active_encoders(), 0);

    // Subsequent drops outside any encoder destroy immediately again.
    drop(FakeOwned::new(12, Rc::clone(&destroyed), Rc::clone(&reg)));
    assert_eq!(*destroyed.borrow(), vec![10, 11, 12]);
}

#[test]
fn deferred_retirement_waits_for_all_overlapping_encoders_and_unsubmitted_drops() {
    let destroyed = Rc::new(RefCell::new(Vec::new()));
    let reg = Rc::new(RefCell::new(DeferRegistry::<FakeHandle>::default()));

    let enc_a = reg.borrow_mut().begin_encoder();
    let enc_b = reg.borrow_mut().begin_encoder();

    drop(FakeOwned::new(20, Rc::clone(&destroyed), Rc::clone(&reg)));
    assert!(destroyed.borrow().is_empty());

    // Encoder A drops unsubmitted (or finishes directly) while B is still open: stays parked.
    let after_a = reg.borrow_mut().end_encoder(&enc_a);
    assert!(after_a.is_empty());
    assert_eq!(reg.borrow().active_encoders(), 1);
    assert_eq!(reg.borrow().retired_len(), 1);

    // Duplicate end_encoder on A is idempotent.
    assert!(reg.borrow_mut().end_encoder(&enc_a).is_empty());
    assert_eq!(reg.borrow().active_encoders(), 1);

    // Encoder B finishes (or drops unsubmitted): parked handle destroys now.
    let after_b = reg.borrow_mut().end_encoder(&enc_b);
    for h in after_b {
        h.destroy();
    }
    assert_eq!(*destroyed.borrow(), vec![20]);
    assert_eq!(reg.borrow().active_encoders(), 0);
    assert_eq!(reg.borrow().retired_len(), 0);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn owned_gpu_texture_and_buffer_lifecycle_and_into_inner() {
    let Some((device, queue)) = crate::tests::gpu() else { return };
    let tex = OwnedTexture::from(device.create_texture(&wgpu::TextureDescriptor {
        label: Some("owned test tex"),
        size: wgpu::Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    }));
    assert_eq!(tex.width(), 4);
    assert_eq!(tex.as_ref().height(), 4);
    let cloned = tex.clone_handle();
    assert_eq!(tex, cloned);
    let raw = tex.into_inner();
    assert_eq!(raw, cloned);

    let buf = OwnedBuffer::from(device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("owned test buf"),
        size: 64,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    }));
    assert_eq!(buf.size(), 64);
    let mut encoder = device.create_command_encoder(&Default::default());
    track_encoder(&mut encoder);
    queue.submit([encoder.finish()]);
    flush_retired_after_submit();
    drop(buf);
    drop(raw);
}