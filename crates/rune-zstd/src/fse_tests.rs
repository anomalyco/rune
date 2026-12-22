use super::*;

fn extract_ref(data: &[u8], lo: usize, n: u8) -> u32 {
    let byte = lo / 8;
    let shift = lo % 8;
    let mut v = 0u64;
    let take = (data.len() - byte).min(8);
    for i in 0..take {
        v |= u64::from(data[byte + i]) << (i * 8);
    }
    ((v >> shift) & ((1u64 << n) - 1)) as u32
}

#[test]
fn rev_bit_reader_rejects_empty_and_zero_sentinel() {
    let cases: &[&[u8]] = &[&[], &[0x00], &[0xFF, 0x00], &[1, 2, 3, 4, 5, 6, 7, 8, 0]];
    for bad in cases {
        assert_eq!(RevBitReader::new(bad).err(), Some(ZstdError::MalformedBitstream));
    }
}

#[test]
fn rev_bit_reader_all_sentinels_and_refill_boundaries() {
    let widths: [u8; 10] = [0, 1, 2, 5, 8, 11, 16, 24, 31, 32];
    for len in 1..=24usize {
        for shift in 0..8u8 {
            let mut data = vec![0u8; len];
            for (i, b) in data[..len - 1].iter_mut().enumerate() {
                *b = (i as u8).wrapping_mul(53).wrapping_add(shift.wrapping_mul(17));
            }
            let sentinel = 1u8 << shift;
            data[len - 1] = sentinel | ((len as u8).wrapping_mul(29) & (sentinel - 1));
            let mut br = RevBitReader::new(&data).unwrap();
            let mut pos = (len - 1) * 8 + usize::from(shift);
            assert_eq!(br.remaining(), pos);
            assert_eq!(br.is_empty(), pos == 0);
            assert_eq!(br.peek_padded(0), 0);
            assert_eq!(br.read_bits(0), Ok(0));
            assert_eq!(br.consume(0), Ok(()));
            for &w in widths.iter().cycle().take(48) {
                let w_usize = usize::from(w);
                if w_usize == 0 {
                    assert_eq!(br.read_bits(0), Ok(0));
                    continue;
                }
                let expected_peek = if pos >= w_usize {
                    extract_ref(&data, pos - w_usize, w)
                } else if pos == 0 {
                    0
                } else {
                    extract_ref(&data, 0, pos as u8) << (w - pos as u8)
                };
                assert_eq!(br.peek_padded(w), expected_peek);
                if w_usize <= pos {
                    pos -= w_usize;
                    assert_eq!(br.read_bits(w), Ok(extract_ref(&data, pos, w)));
                } else {
                    assert_eq!(br.read_bits(w), Err(ZstdError::MalformedBitstream));
                    assert_eq!(br.consume(w), Err(ZstdError::MalformedBitstream));
                }
                assert_eq!(br.remaining(), pos);
            }
            while pos > 0 {
                let step = pos.min(32) as u8;
                pos -= usize::from(step);
                assert_eq!(br.read_bits(step), Ok(extract_ref(&data, pos, step)));
            }
            assert!(br.is_empty());
            assert_eq!(br.peek_padded(11), 0);
            assert_eq!(br.read_bits(1), Err(ZstdError::MalformedBitstream));
            assert_eq!(br.consume(1), Err(ZstdError::MalformedBitstream));
        }
    }
}

#[test]
fn predef_dec_tables_and_read_into_match_runtime() {
    assert_eq!(
        PredefDecTables::LL,
        FseTable::from_probs(&PREDEF_LL, PREDEF_LL_LOG)
            .unwrap()
            .entries
            .as_slice()
    );
    assert_eq!(
        PredefDecTables::OF,
        FseTable::from_probs(&PREDEF_OF, PREDEF_OF_LOG)
            .unwrap()
            .entries
            .as_slice()
    );
    assert_eq!(
        PredefDecTables::ML,
        FseTable::from_probs(&PREDEF_ML, PREDEF_ML_LOG)
            .unwrap()
            .entries
            .as_slice()
    );
    let hdr = [0x10u8, 0x3F];
    let (owned, used_owned) = FseTable::read(&hdr, 12, 6).unwrap();
    let mut stack = [FseEntry::default(); 64];
    let (log, used_stack) = FseTable::read_into(&hdr, 12, 6, &mut stack).unwrap();
    assert_eq!(log, owned.accuracy_log);
    assert_eq!(used_stack, used_owned);
    assert_eq!(&stack[..1usize << log], owned.entries.as_slice());
}
