use super::{
    encode_pages, rgba_to_rgb_on_white, rgba_to_rgb_on_white_into, rle_decode, rle_encode,
    rle_encode_into,
};
use crate::print::{PrintOptions, PrintPage};

fn reference_over_white_rgb(rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity((rgba.len() / 4) * 3);
    for px in rgba.as_chunks::<4>().0 {
        out.extend_from_slice(&crate::pixels::over_white(*px));
    }
    out
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> usize {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
        .expect("subslice present")
}

/// Extracts the raw dictionary header and stream bytes for image XObject `obj_id`.
fn extract_image_stream(pdf: &[u8], obj_id: usize) -> (Vec<u8>, Vec<u8>) {
    let obj_marker = format!("{obj_id} 0 obj\n");
    let obj_start = find_subslice(pdf, obj_marker.as_bytes()) + obj_marker.len();
    let stream_tag = b"\nstream\n";
    let dict_end = obj_start + find_subslice(&pdf[obj_start..], stream_tag);
    let dict = &pdf[obj_start..dict_end];
    let len_tag = b"/Length ";
    let len_start = find_subslice(dict, len_tag) + len_tag.len();
    let len_str = std::str::from_utf8(&dict[len_start..]).expect("ASCII dict");
    let stream_len: usize = len_str
        .split_whitespace()
        .next()
        .expect("length token")
        .parse()
        .expect("numeric stream length");
    let data_start = dict_end + stream_tag.len();
    let data_end = data_start + stream_len;
    assert!(pdf[data_end..].starts_with(b"\nendstream\nendobj\n"));
    (dict.to_vec(), pdf[data_start..data_end].to_vec())
}

#[test]
fn rgba_to_rgb_bulk_white_and_transparent_parity() {
    let mut cases: Vec<Vec<u8>> = vec![
        vec![],
        vec![1, 2, 3],
        vec![0xFF; 4 * 64],
        vec![0x00; 4 * 64],
        // Transparent pixels with non-zero RGB must still composite to white.
        vec![12, 34, 56, 0, 200, 100, 50, 0, 255, 255, 255, 255, 1, 2, 3, 255, 0, 0, 0, 0],
        // Trailing bytes past a 4-byte pixel boundary are ignored identically.
        vec![255, 255, 255, 255, 10, 20, 30, 128, 99, 88],
    ];

    // Sweep every alpha value across representative RGB corners.
    let mut sweep = Vec::with_capacity(256 * 6 * 4);
    for a in 0u8..=255 {
        for &(r, g, b) in &[
            (0, 0, 0),
            (1, 2, 3),
            (127, 128, 129),
            (254, 10, 200),
            (255, 255, 255),
            (a, 255 - a, a.wrapping_mul(37)),
        ] {
            sweep.extend_from_slice(&[r, g, b, a]);
        }
    }
    cases.push(sweep);

    for rgba in &cases {
        let expected = reference_over_white_rgb(rgba);
        assert_eq!(rgba_to_rgb_on_white(rgba), expected);
    }
}

#[test]
fn rgba_to_rgb_scratch_reuses_capacity_without_bleed() {
    let mut scratch = Vec::new();

    let small = vec![10, 20, 30, 255, 0, 0, 0, 0];
    rgba_to_rgb_on_white_into(&small, &mut scratch);
    assert_eq!(scratch, reference_over_white_rgb(&small));

    let large: Vec<u8> = (0u32..(16 * 16))
        .flat_map(|i| {
            let v = i as u8;
            [v, v.wrapping_mul(7), 200, if i % 5 == 0 { 0 } else { 255 }]
        })
        .collect();
    rgba_to_rgb_on_white_into(&large, &mut scratch);
    assert_eq!(scratch, reference_over_white_rgb(&large));
    let peak_cap = scratch.capacity();
    assert!(peak_cap >= 16 * 16 * 3);

    // Equal-size page does not reallocate.
    let equal = vec![0xFF; 16 * 16 * 4];
    rgba_to_rgb_on_white_into(&equal, &mut scratch);
    assert_eq!(scratch.capacity(), peak_cap);
    assert_eq!(scratch, vec![0xFF; 16 * 16 * 3]);

    // Smaller page keeps capacity and leaves no stale trailing bytes.
    let tiny = vec![42, 84, 126, 200];
    rgba_to_rgb_on_white_into(&tiny, &mut scratch);
    assert_eq!(scratch.capacity(), peak_cap);
    assert_eq!(scratch, reference_over_white_rgb(&tiny));

    // Empty page clears length while preserving capacity.
    rgba_to_rgb_on_white_into(&[], &mut scratch);
    assert!(scratch.is_empty());
    assert_eq!(scratch.capacity(), peak_cap);
}

#[test]
fn rle_bounded_parity_and_early_abort() {
    let cases: Vec<Vec<u8>> = vec![
        vec![],
        vec![7],
        vec![7, 7],
        vec![7, 7, 7],
        vec![7, 7, 7, 7],
        vec![1, 2, 7, 7, 7, 7],
        vec![1, 7, 7, 7, 7, 7],
        vec![0xFF; 127],
        vec![0xFF; 128],
        vec![0xFF; 129],
        vec![0xFF; 256],
        vec![0xFF; 300],
        (0u8..=255).collect(),
        [vec![1, 2, 3, 4], vec![9; 130], vec![5, 6, 7, 7, 8], vec![0; 64]].concat(),
    ];

    let mut scratch = Vec::new();
    for case in &cases {
        let full = rle_encode(case);
        assert_eq!(full.last().copied(), Some(128));
        assert_eq!(rle_decode(&full).expect("valid RLE"), *case);

        // Exact limit (including the 128 EOD marker) succeeds with byte-for-byte parity.
        assert!(rle_encode_into(case, full.len(), &mut scratch));
        assert_eq!(scratch, full);

        // One byte tighter aborts early without finishing the full stream.
        assert!(!rle_encode_into(case, full.len() - 1, &mut scratch));
        assert!(scratch.len() < full.len());
    }

    // Tight limit on incompressible data aborts before allocating or emitting the first packet.
    let mut fresh = Vec::new();
    let incompressible: Vec<u8> = (0u8..=255).cycle().take(1024).collect();
    assert!(!rle_encode_into(&incompressible, 16, &mut fresh));
    assert!(fresh.is_empty());
    assert_eq!(fresh.capacity(), 0);

    // Raw-length abort stops before writing the trailing packets and stays within `max_len`.
    let raw_limit = incompressible.len() - 1;
    assert!(!rle_encode_into(&incompressible, raw_limit, &mut fresh));
    assert!(fresh.len() < raw_limit);
    let peak_cap = fresh.capacity();
    assert!(peak_cap > 0 && peak_cap <= raw_limit);

    // Reusing `fresh` on a smaller compressible payload succeeds without reallocating.
    let white = vec![0xFF; 512];
    assert!(rle_encode_into(&white, white.len() - 1, &mut fresh));
    assert_eq!(fresh.capacity(), peak_cap);
    assert_eq!(fresh, rle_encode(&white));

    // Zero limit always returns false even for empty input; limit 1 accepts empty input (`[128]`).
    assert!(!rle_encode_into(&[], 0, &mut fresh));
    assert!(rle_encode_into(&[], 1, &mut fresh));
    assert_eq!(fresh, vec![128]);
}

#[test]
fn encode_pages_multipage_matches_single_page_streams() {
    let white_portrait = PrintPage::from_rgba(8, 12, vec![0xFF; 8 * 12 * 4]).expect("white");
    let clear_square = PrintPage::from_rgba(6, 6, vec![0; 6 * 6 * 4]).expect("clear");
    let noisy_landscape = PrintPage::from_rgba(
        20,
        10,
        (0u32..(20 * 10))
            .flat_map(|i| {
                let v = i.wrapping_mul(31).wrapping_add(17) as u8;
                [v, v.wrapping_mul(3), v.wrapping_add(91), 255]
            })
            .collect(),
    )
    .expect("noisy");
    let tint_small = PrintPage::from_rgba(4, 4, [200u8, 100, 50, 128].repeat(16)).expect("tint");
    // Exact-tie RLE length == raw length (6 bytes) -> must emit raw RGB without /Filter.
    let tie_2x1 = PrintPage::from_rgba(2, 1, vec![10, 20, 30, 255, 30, 30, 30, 255]).expect("tie");
    // RLE length == raw length - 1 (5 < 6) -> must emit /RunLengthDecode.
    let win_2x1 = PrintPage::from_rgba(2, 1, vec![10, 30, 30, 255, 30, 30, 30, 255]).expect("win");

    let pages = [white_portrait, clear_square, noisy_landscape, tint_small, tie_2x1, win_2x1];
    let opts = PrintOptions::new().job_name("Scratch Reuse");
    let multi = encode_pages(&pages, &opts).expect("encode multi-page");

    for (idx, page) in pages.iter().enumerate() {
        let single = encode_pages(std::slice::from_ref(page), &opts).expect("encode single page");
        let (multi_dict, multi_stream) = extract_image_stream(&multi, 6 + idx * 3);
        let (single_dict, single_stream) = extract_image_stream(&single, 6);
        assert_eq!(multi_dict, single_dict, "page {} dict mismatch", idx + 1);
        assert_eq!(multi_stream, single_stream, "page {} stream mismatch", idx + 1);
    }

    let (tie_dict, tie_stream) = extract_image_stream(&multi, 6 + 4 * 3);
    assert!(!String::from_utf8_lossy(&tie_dict).contains("/RunLengthDecode"));
    assert_eq!(tie_stream, vec![10, 20, 30, 30, 30, 30]);

    let (win_dict, win_stream) = extract_image_stream(&multi, 6 + 5 * 3);
    assert!(String::from_utf8_lossy(&win_dict).contains("/RunLengthDecode"));
    assert_eq!(win_stream, vec![0, 10, 252, 30, 128]);
}
