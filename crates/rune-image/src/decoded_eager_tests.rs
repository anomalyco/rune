use super::{Mip, MipChain};

fn make_mip(width: u32, height: u32, fill: u8) -> Mip {
    Mip {
        width,
        height,
        pixels: vec![fill; (width as usize) * (height as usize) * 4].into_boxed_slice(),
    }
}

#[test]
fn from_eager_preserves_mip0_and_tail_without_copying_pixels() {
    let mip0 = make_mip(4, 4, 0x10);
    let mip1 = make_mip(2, 2, 0x20);
    let mip2 = make_mip(1, 1, 0x30);
    let ptrs = [
        mip0.pixels.as_ptr(),
        mip1.pixels.as_ptr(),
        mip2.pixels.as_ptr(),
    ];

    let chain = MipChain::from_eager(vec![mip0, mip1, mip2]);
    assert_eq!(chain.len(), 3);
    assert_eq!(chain.base_size(), Some([4, 4]));
    assert!(chain.sub.get().is_some());
    assert_eq!(chain.materialized_bytes(), 64 + 16 + 4);

    let m0 = chain.get(0).expect("mip 0");
    let m1 = chain.get(1).expect("mip 1");
    let m2 = chain.get(2).expect("mip 2");
    assert_eq!(
        (m0.width, m0.height, m0.pixels[0], m0.pixels.as_ptr()),
        (4, 4, 0x10, ptrs[0])
    );
    assert_eq!(
        (m1.width, m1.height, m1.pixels[0], m1.pixels.as_ptr()),
        (2, 2, 0x20, ptrs[1])
    );
    assert_eq!(
        (m2.width, m2.height, m2.pixels[0], m2.pixels.as_ptr()),
        (1, 1, 0x30, ptrs[2])
    );
    assert!(chain.get(3).is_none());
}

#[test]
fn from_eager_single_mip_leaves_sub_uninitialized() {
    let mip0 = make_mip(2, 2, 0x7f);
    let ptr0 = mip0.pixels.as_ptr();
    let chain = MipChain::from_eager(vec![mip0]);
    assert_eq!(chain.len(), 2);
    assert!(chain.sub.get().is_none());
    assert_eq!(chain.materialized_bytes(), 16);
    let m0 = chain.get(0).expect("mip 0");
    assert_eq!(
        (m0.width, m0.height, m0.pixels[0], m0.pixels.as_ptr()),
        (2, 2, 0x7f, ptr0)
    );
}

#[test]
#[should_panic(expected = "MipChain::from_eager requires at least mip 0")]
fn from_eager_empty_panics() {
    let _ = MipChain::from_eager(Vec::new());
}
