use super::*;

#[test]
fn crops_are_checked_into_the_frame_instead_of_saturating() {
    let frame = (100u32, 50u32);
    assert_eq!(strip::crops_px(&[[0.0, 0.0, 10.0, 20.0]], 2.0, frame), Ok(vec![[0, 0, 20, 40]]));
    assert_eq!(strip::crops_px(&[], 2.0, frame), Ok(Vec::new()));
    // Each edge that is not a whole pixel of the frame is an error naming the flag, not a
    // saturated u32 that wraps the tile or slices past the pixels later.
    assert!(strip::crops_px(&[[49.0, 0.0, 10.0, 10.0]], 2.0, frame).is_err(), "one pixel past the right edge");
    assert!(strip::crops_px(&[[0.0, 0.0, 200.0, 10.0]], 2.0, frame).is_err(), "wider than the frame");
    assert!(strip::crops_px(&[[-1.0, 0.0, 10.0, 10.0]], 2.0, frame).is_err(), "negative");
    assert!(strip::crops_px(&[[0.0, 0.0, 0.0, 10.0]], 2.0, frame).is_err(), "empty");
    assert!(strip::crops_px(&[[0.0, 0.0, 10.0, f32::INFINITY]], 2.0, frame).is_err(), "not finite");
    assert!(strip::crops_px(&[[f32::NAN, 0.0, 10.0, 10.0]], 2.0, frame).is_err(), "NaN");
    assert!(strip::crops_px(&[[0.0, 0.0, 1e30, 10.0]], 2.0, frame).is_err(), "beyond u32");
    let err = strip::crops_px(&[[0.0, 0.0, 200.0, 10.0]], 2.0, frame).unwrap_err();
    assert_eq!(err, "--crop 0,0,200,10 is outside the 100x50 frame");
}

#[test]
fn a_saturated_crop_is_rejected_not_wrapped() {
    // u32::MAX as f32 rounds up to 2^32; scaled it would saturate to u32::MAX and wrap x + cw.
    let max = u32::MAX as f32;
    assert!(strip::crops_px(&[[max, 0.0, max, 1.0]], 2.0, (1920, 1080)).is_err());
    assert!(strip::crops_px(&[[u32::MAX as f32, 0.0, u32::MAX as f32, 1.0]], 1.0, (u32::MAX, 1)).is_err());
}

#[test]
fn a_checked_crop_tiles_and_slices_without_panicking() {
    let (w, h) = (4u32, 4u32);
    let px = vec![7u8; (w * h * 4) as usize];
    let crops = strip::crops_px(&[[1.0, 1.0, 2.0, 2.0]], 1.0, (w, h)).unwrap();
    let tiled = strip::tile(&px, w, h, &crops, 0);
    assert_eq!(tiled.len(), 2 * 2 * 4, "the tile holds the crop's pixels");
    assert!(tiled.iter().all(|b| *b == 7), "and only the crop's pixels");
    assert_eq!(crop::crop(&px, w, crops[0]).len(), 2 * 2 * 4);
}

#[test]
fn an_out_of_frame_tile_is_empty_not_a_panic() {
    let px = vec![0u8; 4 * 4 * 4];
    assert!(strip::tile(&px, 4, 4, &[[3, 0, 2, 2]], 0).is_empty(), "a rect past the edge");
    assert!(strip::tile(&px, 4, 4, &[[u32::MAX - 1, 0, 2, 1]], 0).is_empty(), "one whose right edge wraps u32");
    assert!(strip::tile(&px, 4, 4, &[[u32::MAX, 0, u32::MAX, 1]], 0).is_empty(), "the spec rect whose x + cw wraps u32");
    assert!(strip::tile(&px, 4, 4, &[[0, 0, u32::MAX, u32::MAX]], 0).is_empty(), "a rect no frame can hold");
    assert!(strip::tile(&px, 4, 4, &[[0, 0, 0, 1]], 0).is_empty(), "an empty rect");
}

#[test]
fn a_strip_s_tile_size_stacks_its_crops_with_the_gap() {
    assert_eq!(strip::tile_size(4, 4, &[], 2), (4, 4), "no crops: the frame");
    assert_eq!(strip::tile_size(4, 4, &[[0, 0, 3, 2], [1, 0, 2, 3]], 2), (3, 7), "the widest crop, heights and one gap");
    assert_eq!(strip::tile_size(4, 4, &[[0, 0, 1, 1]], u32::MAX), (1, 1), "a lone crop takes no gap");
}
