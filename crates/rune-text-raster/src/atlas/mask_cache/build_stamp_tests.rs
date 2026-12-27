use super::{
    PE_DOS_HEADER_BYTES, PE_HEADER_PAGE, PE_LFANEW_OFFSET, PE_NT_FILE_HEADER_BYTES,
    PE_TIMESTAMP_OFFSET, build_stamp, parse_pe_timestamp,
};

fn synthetic_pe_header(pe_offset: usize, stamp: u32) -> Vec<u8> {
    let mut buf = vec![0u8; PE_HEADER_PAGE];
    buf[0..2].copy_from_slice(b"MZ");
    buf[PE_LFANEW_OFFSET..PE_LFANEW_OFFSET + 4].copy_from_slice(&(pe_offset as u32).to_le_bytes());
    buf[pe_offset..pe_offset + 4].copy_from_slice(b"PE\0\0");
    buf[pe_offset + PE_TIMESTAMP_OFFSET..pe_offset + PE_TIMESTAMP_OFFSET + 4]
        .copy_from_slice(&stamp.to_le_bytes());
    buf
}

#[test]
fn parse_pe_timestamp_reads_valid_header_and_boundary_offsets() {
    let std_pe = synthetic_pe_header(0x80, 0x6789_ABCD);
    assert_eq!(parse_pe_timestamp(&std_pe), Some(0x6789_ABCD));

    // Exact lower bound (immediately after 64-byte DOS header).
    let low_pe = synthetic_pe_header(PE_DOS_HEADER_BYTES, 1);
    assert_eq!(parse_pe_timestamp(&low_pe), Some(1));

    // Exact upper bound (last 24 bytes of the 4 KiB header page).
    let high_offset = PE_HEADER_PAGE - PE_NT_FILE_HEADER_BYTES;
    let high_pe = synthetic_pe_header(high_offset, u32::MAX);
    assert_eq!(parse_pe_timestamp(&high_pe), Some(u64::from(u32::MAX)));

    // Unaligned e_lfanew within bounds still parses cleanly.
    let unaligned_pe = synthetic_pe_header(0x81, 0x1234_5678);
    assert_eq!(parse_pe_timestamp(&unaligned_pe), Some(0x1234_5678));
}

#[test]
fn parse_pe_timestamp_rejects_zero_stamp_bad_magic_and_out_of_bounds_lfanew() {
    // Zero timestamp keeps the cache disabled.
    let zero_stamp = synthetic_pe_header(0x80, 0);
    assert_eq!(parse_pe_timestamp(&zero_stamp), None);

    // Truncated header shorter than IMAGE_DOS_HEADER.
    assert_eq!(parse_pe_timestamp(&[]), None);
    assert_eq!(
        parse_pe_timestamp(&synthetic_pe_header(0x80, 7)[..PE_DOS_HEADER_BYTES - 1]),
        None
    );

    // Missing/corrupt DOS "MZ" magic.
    let mut bad_dos = synthetic_pe_header(0x80, 0xCAFE_BABE);
    bad_dos[0..2].copy_from_slice(b"ZM");
    assert_eq!(parse_pe_timestamp(&bad_dos), None);

    // Missing/corrupt NT "PE\0\0" signature.
    let mut bad_pe = synthetic_pe_header(0x80, 0xCAFE_BABE);
    bad_pe[0x80..0x84].copy_from_slice(b"NE\0\0");
    assert_eq!(parse_pe_timestamp(&bad_pe), None);

    // e_lfanew overlapping IMAGE_DOS_HEADER.
    for low in [0u32, 0x04, 0x38, (PE_DOS_HEADER_BYTES - 1) as u32] {
        let mut overlap = vec![0u8; PE_HEADER_PAGE];
        overlap[0..2].copy_from_slice(b"MZ");
        overlap[PE_LFANEW_OFFSET..PE_LFANEW_OFFSET + 4].copy_from_slice(&low.to_le_bytes());
        assert_eq!(parse_pe_timestamp(&overlap), None);
    }

    // e_lfanew past the header page or overflowing 32-bit pe + 8 / pe + 24 arithmetic.
    for bad_offset in [
        (PE_HEADER_PAGE - PE_NT_FILE_HEADER_BYTES + 1) as u32,
        PE_HEADER_PAGE as u32,
        u32::MAX - 23,
        u32::MAX - 7,
        u32::MAX,
    ] {
        let mut oob = vec![0u8; PE_HEADER_PAGE];
        oob[0..2].copy_from_slice(b"MZ");
        oob[PE_LFANEW_OFFSET..PE_LFANEW_OFFSET + 4].copy_from_slice(&bad_offset.to_le_bytes());
        assert_eq!(parse_pe_timestamp(&oob), None);
    }
}

#[cfg(not(target_os = "windows"))]
#[test]
fn build_stamp_is_none_off_windows() {
    assert_eq!(build_stamp(), None);
}

#[cfg(target_os = "windows")]
#[test]
fn build_stamp_reads_current_module_without_faulting() {
    let _ = build_stamp();
}
