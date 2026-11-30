use super::*;

#[test]
fn parse_wav_rejects_excessive_sample_rate_and_wav_header_saturates() {
    let make = |rate: u32| {
        let mut b = Vec::new();
        b.extend_from_slice(b"RIFF\0\0\0\0WAVEfmt ");
        b.extend_from_slice(&16u32.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes()); // PCM
        b.extend_from_slice(&1u16.to_le_bytes()); // mono
        b.extend_from_slice(&rate.to_le_bytes());
        b.extend_from_slice(&rate.saturating_mul(2).to_le_bytes());
        b.extend_from_slice(&2u16.to_le_bytes());
        b.extend_from_slice(&16u16.to_le_bytes());
        b.extend_from_slice(b"data");
        b.extend_from_slice(&2u32.to_le_bytes());
        b.extend_from_slice(&0i16.to_le_bytes());
        b
    };
    assert_eq!(parse_wav(&make(768_000)).unwrap().0, 768_000);
    assert!(parse_wav(&make(768_001)).is_err());
    assert!(parse_wav(&make(0xC000_0000)).is_err());

    let h = wav_header(u32::MAX, u32::MAX);
    assert_eq!(&h[0..4], b"RIFF");
    assert_eq!(u32::from_le_bytes([h[4], h[5], h[6], h[7]]), u32::MAX);
    assert_eq!(u32::from_le_bytes([h[28], h[29], h[30], h[31]]), u32::MAX.saturating_mul(2));
}
