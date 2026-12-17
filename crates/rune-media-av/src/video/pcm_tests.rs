use super::decode_f32_samples;

fn bytes_of(values: &[f32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_ne_bytes()).collect()
}

#[test]
fn decodes_interleaved_samples_in_order() {
    let values = [0.0, -1.0, 0.5, 1.0, f32::MIN_POSITIVE, -0.25];
    assert_eq!(decode_f32_samples(&bytes_of(&values)), values);
}

#[test]
fn decodes_from_every_unaligned_offset() {
    let values = [0.125f32, -0.75, 0.999, -0.001];
    let bytes = bytes_of(&values);
    for offset in 0..4 {
        let mut backing = vec![0xAAu8; offset];
        backing.extend_from_slice(&bytes);
        // One of four consecutive offsets is misaligned for `f32` wherever the Vec lands.
        assert_eq!(decode_f32_samples(&backing[offset..]), values, "offset {offset}");
    }
}

#[test]
fn empty_buffer_decodes_to_no_samples() {
    assert!(decode_f32_samples(&[]).is_empty());
}

#[test]
fn trailing_partial_sample_is_dropped() {
    let mut bytes = bytes_of(&[0.5, -0.5]);
    for extra in 1..4 {
        bytes.push(0x7F);
        assert_eq!(decode_f32_samples(&bytes), [0.5, -0.5], "{extra} extra bytes");
    }
    assert!(decode_f32_samples(&[1, 2, 3]).is_empty());
}

#[test]
fn preserves_sample_bits() {
    let values = [f32::NAN, f32::INFINITY, -0.0, f32::from_bits(1)];
    let decoded = decode_f32_samples(&bytes_of(&values));
    let bits = |v: &[f32]| v.iter().map(|f| f.to_bits()).collect::<Vec<_>>();
    assert_eq!(bits(&decoded), bits(&values));
}
