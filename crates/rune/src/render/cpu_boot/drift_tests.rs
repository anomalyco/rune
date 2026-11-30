use super::{Pixels, drift};

/// A frame whose size says more than its buffer holds compares what the buffer holds, as zeros
/// past it, instead of reading past the end.
#[test]
fn drift_reads_no_pixel_past_a_short_buffer() {
    let cpu = vec![255u8; 4 * 4 * 4];
    let short = vec![255u8; 4 * 4 * 2];
    let d = drift(Pixels::bgra(&cpu, 4, 4, 16), Pixels::rgba(&short, 4, 4, 16));
    assert_eq!(d.pixels, 16);
    assert_eq!(d.differ, 8, "the rows the short buffer lacks differ: {d:?}");
    // A stride that overflows the index arithmetic, and a size far past an empty buffer.
    let d = drift(Pixels::bgra(&cpu, 4, 4, usize::MAX), Pixels::bgra(&[], 4, 4, 16));
    assert_eq!(d.differ, 4, "only the first row, the one both strides reach, is read: {d:?}");
    // Every pixel the buffers do hold still counts as before.
    let d = drift(Pixels::bgra(&cpu, 4, 4, 16), Pixels::bgra(&cpu, 4, 4, 16));
    assert_eq!((d.pixels, d.differ, d.max), (16, 0, 0));
}
