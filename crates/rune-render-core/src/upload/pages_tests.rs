//! Unit tests for checked glyph-atlas row byte ranges and power-of-two row sizing.

use crate::{ATLAS_PAGE0_START_ROWS, ATLAS_SIZE, ATLAS_START_ROWS};

use super::{checked_atlas_rows_pow2, checked_row_byte_range};

#[test]
fn checked_row_byte_range_handles_zero_dims_height_clamp_and_above_4gib_offsets() {
    // Zero width, height, or block size returns None.
    assert_eq!(checked_row_byte_range(0, 16, 4, 1024, (0, 4)), None);
    assert_eq!(checked_row_byte_range(16, 0, 4, 1024, (0, 4)), None);
    assert_eq!(checked_row_byte_range(16, 16, 0, 1024, (0, 4)), None);

    // Empty or inverted row ranges and out-of-bounds starts return None.
    assert_eq!(checked_row_byte_range(16, 16, 1, 256, (4, 4)), None);
    assert_eq!(checked_row_byte_range(16, 16, 1, 256, (8, 4)), None);
    assert_eq!(checked_row_byte_range(16, 16, 1, 256, (16, 20)), None);

    // Clamps y1 against both texture height and available complete rows in `data_len`.
    assert_eq!(checked_row_byte_range(16, 4, 1, 160, (2, 10)), Some((2, 32..64)));
    assert_eq!(checked_row_byte_range(16, 10, 1, 50, (1, 10)), Some((1, 16..48)));
    assert_eq!(checked_row_byte_range(16, 10, 1, 15, (0, 10)), None);

    // Large width * block cannot wrap to a smaller stride or divide by zero.
    assert_eq!(checked_row_byte_range(u32::MAX, 8, 4, 1024, (0, 2)), None);

    // Offsets past 4 GiB stay exact on 64-bit targets instead of wrapping u32 * u32,
    // and return None cleanly on 32-bit targets.
    #[cfg(target_pointer_width = "64")]
    {
        let width: u32 = 1 << 20;
        let height: u32 = 2048;
        let block: u32 = 4;
        let stride = (width as usize) * (block as usize);
        let data_len = stride * (height as usize);
        let start = 1024usize * stride;
        let end = 1025usize * stride;
        assert_eq!(start, 1usize << 32);
        assert_eq!(
            checked_row_byte_range(width, height, block, data_len, (1024, 1025)),
            Some((1024, start..end)),
        );
        // `data_len / stride` above `u32::MAX` clamps safely to `height`.
        assert_eq!(
            checked_row_byte_range(1, 4, 1, 1usize << 34, (1, u32::MAX)),
            Some((1, 1..4)),
        );
    }
    #[cfg(target_pointer_width = "32")]
    {
        assert_eq!(checked_row_byte_range(1 << 20, 2048, 4, usize::MAX, (1024, 1025)), None);
    }
}

#[test]
fn checked_atlas_rows_pow2_never_panics_above_2_pow_31() {
    assert_eq!(checked_atlas_rows_pow2(0, ATLAS_PAGE0_START_ROWS), ATLAS_PAGE0_START_ROWS);
    assert_eq!(checked_atlas_rows_pow2(1, ATLAS_START_ROWS), ATLAS_START_ROWS);
    assert_eq!(checked_atlas_rows_pow2(ATLAS_START_ROWS, ATLAS_START_ROWS), ATLAS_START_ROWS);
    assert_eq!(
        checked_atlas_rows_pow2(ATLAS_START_ROWS + 1, ATLAS_START_ROWS),
        (ATLAS_START_ROWS * 2).min(ATLAS_SIZE),
    );
    assert_eq!(checked_atlas_rows_pow2(ATLAS_SIZE, ATLAS_START_ROWS), ATLAS_SIZE);
    assert_eq!(checked_atlas_rows_pow2(1 << 31, ATLAS_START_ROWS), ATLAS_SIZE);
    assert_eq!(checked_atlas_rows_pow2((1 << 31) + 1, ATLAS_START_ROWS), ATLAS_SIZE);
    assert_eq!(checked_atlas_rows_pow2(u32::MAX, ATLAS_PAGE0_START_ROWS), ATLAS_SIZE);
    assert_eq!(checked_atlas_rows_pow2(128, ATLAS_SIZE.saturating_add(1)), ATLAS_SIZE);
}
