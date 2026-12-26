use super::parse_pe_build_stamp;

#[test]
fn parses_valid_pe_build_stamp_and_rejects_malformed_headers() {
    let mut header = vec![0u8; 4096];
    header[0..2].copy_from_slice(b"MZ");
    header[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
    header[0x80..0x84].copy_from_slice(b"PE\0\0");
    header[0x88..0x8c].copy_from_slice(&0x6543_210fu32.to_le_bytes());
    assert_eq!(parse_pe_build_stamp(&header), Some(0x6543_210f));

    // Zero stamp returns None.
    let mut zero_stamp = header.clone();
    zero_stamp[0x88..0x8c].copy_from_slice(&0u32.to_le_bytes());
    assert_eq!(parse_pe_build_stamp(&zero_stamp), None);

    // Missing DOS "MZ" magic returns None.
    let mut no_mz = header.clone();
    no_mz[0] = b'X';
    assert_eq!(parse_pe_build_stamp(&no_mz), None);

    // Bad PE signature returns None.
    let mut no_pe = header.clone();
    no_pe[0x80] = b'X';
    assert_eq!(parse_pe_build_stamp(&no_pe), None);

    // Wrapping e_lfanew (`pe + 8` overflows on 32-bit without checked math) returns None.
    let mut wrap_pe = header;
    wrap_pe[0x3c..0x40].copy_from_slice(&(u32::MAX - 4).to_le_bytes());
    assert_eq!(parse_pe_build_stamp(&wrap_pe), None);
}
