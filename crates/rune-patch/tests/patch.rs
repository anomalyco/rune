//! Integration, wire-format, round-trip, streaming, and adversarial tests for `rune-patch`.

use rune_patch::{
    Control, DiffParams, HEADER_LEN, MAGIC, Match, PatchError, SliceReader, Translator, VERSION,
    Writer, diff, diff_into, diff_into_with_params, diff_matches, diff_with_params, patch,
    patch_into, patch_into_with_limit, patch_with_limit,
};

const HEADER: [u8; HEADER_LEN] = [0xDF, 0xB1, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00];

const U64_MAX_VARINT: [u8; 10] = [0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x01];
const I64_MAX_VARINT: [u8; 10] = [0xFE, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x01];
const I64_MIN_VARINT: [u8; 10] = [0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x01];

/// Hand-verified `bipatch` 1.0.0 vector transforming `b"abcdef"` into `b"abXd!ab"`:
/// - Record 1 (`8..16`): `add=3 [0x00, 0x00, 0xF5]` (`"abX"`), `copy=2 "d!"`, `seek=-3` (`0x05`).
/// - Record 2 (`16..21`): `add=2 [0x00, 0x00]` (`"ab"`), `copy=0`, `seek=0`.
const WIRE_VEC_1: [u8; 21] = [
    0xDF, 0xB1, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00, 0x03, 0x00, 0x00, 0xF5, 0x02, 0x64, 0x21, 0x05,
    0x02, 0x00, 0x00, 0x00, 0x00,
];

/// Hand-verified `bipatch` 1.0.0 vector exercising `0x00`/`0xFF`/`0x80`/`0x7F` wrapping plus both
/// positive (`+1` -> `0x02`) and negative (`-3` -> `0x05`) ZigZag seeks.
const WIRE_VEC_2: [u8; 22] = [
    0xDF, 0xB1, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00, 0x01, 0xFF, 0x00, 0x02, 0x02, 0xFF, 0x01, 0x01,
    0x42, 0x05, 0x01, 0x01, 0x00, 0x00,
];

struct XorShift64(u64);

impl XorShift64 {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn fill_bytes(&mut self, len: usize) -> Vec<u8> {
        let mut out = vec![0u8; len];
        let mut i = 0usize;
        while i < len {
            let bytes = self.next_u64().to_le_bytes();
            let take = (len - i).min(8);
            out[i..i + take].copy_from_slice(&bytes[..take]);
            i += take;
        }
        out
    }
}

fn with_header(body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER_LEN + body.len());
    out.extend_from_slice(&HEADER);
    out.extend_from_slice(body);
    out
}

fn read_all_slice(patch_bytes: &[u8], old: &[u8], chunk_size: usize) -> Result<Vec<u8>, PatchError> {
    let mut reader = SliceReader::new(patch_bytes, old)?;
    assert_eq!(reader.bytes_written(), 0);
    assert_eq!(reader.patch_remaining(), patch_bytes.len() - HEADER_LEN);
    let mut out = Vec::new();
    let mut buf = vec![0u8; chunk_size];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        out.extend_from_slice(&buf[..n]);
        assert_eq!(reader.bytes_written(), out.len());
    }
    assert_eq!(reader.patch_remaining(), 0);
    assert_eq!(reader.read(&mut buf)?, 0);
    Ok(out)
}

fn assert_roundtrip(old: &[u8], new: &[u8]) -> Vec<u8> {
    let delta = diff(old, new).expect("diff failed");
    assert_eq!(&delta[..HEADER_LEN], &HEADER);
    let applied = patch(old, &delta).expect("patch failed");
    assert_eq!(applied, new);
    let exact = patch_with_limit(old, &delta, new.len()).expect("exact limit patch failed");
    assert_eq!(exact, new);
    if !new.is_empty() {
        assert!(matches!(
            patch_with_limit(old, &delta, new.len() - 1),
            Err(PatchError::OutputLimitExceeded { .. })
        ));
    }
    let streamed = read_all_slice(&delta, old, 17).expect("SliceReader failed");
    assert_eq!(streamed, new);
    delta
}

#[test]
fn header_constants_match_bipatch_1_0() {
    assert_eq!(MAGIC, 0xB1DF);
    assert_eq!(VERSION, 0x1000);
    assert_eq!(HEADER_LEN, 8);
    assert_eq!(MAGIC.to_le_bytes(), [0xDF, 0xB1, 0x00, 0x00]);
    assert_eq!(VERSION.to_le_bytes(), [0x00, 0x10, 0x00, 0x00]);
}

#[test]
fn bipatch_wire_vectors_decode_and_encode() {
    assert_eq!(patch(b"abcdef", &WIRE_VEC_1).unwrap(), b"abXd!ab");
    assert_eq!(read_all_slice(&WIRE_VEC_1, b"abcdef", 1).unwrap(), b"abXd!ab");
    assert_eq!(read_all_slice(&WIRE_VEC_1, b"abcdef", 3).unwrap(), b"abXd!ab");
    assert_eq!(read_all_slice(&WIRE_VEC_1, b"abcdef", 64).unwrap(), b"abXd!ab");

    let old2 = [0x00, 0xFF, 0x80, 0x7F];
    let want2 = [0xFF, 0x7F, 0x80, 0x42, 0x00];
    assert_eq!(patch(&old2, &WIRE_VEC_2).unwrap(), want2);
    assert_eq!(read_all_slice(&WIRE_VEC_2, &old2, 1).unwrap(), want2);

    // Exact canonical single-record outputs matching `bidiff` 1.0.0.
    assert_eq!(diff(b"", b"").unwrap(), HEADER);
    assert_eq!(diff(b"abcd", b"").unwrap(), HEADER);
    assert_eq!(
        diff(b"", b"abcd").unwrap(),
        with_header(&[0x00, 0x04, b'a', b'b', b'c', b'd', 0x00])
    );
    assert_eq!(
        diff(b"abcd", b"abcd").unwrap(),
        with_header(&[0x04, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00])
    );
}

#[test]
fn writer_encodes_multibyte_varints_and_zigzag_extremes() {
    let zeros_300 = [0u8; 300];
    let mut encoded = Vec::new();
    let mut writer = Writer::new(&mut encoded).unwrap();
    writer
        .write(&Control {
            add: &zeros_300,
            copy: &[0x99],
            seek: 150,
        })
        .unwrap();
    writer
        .write(&Control {
            add: &[],
            copy: &[],
            seek: -150,
        })
        .unwrap();
    writer
        .write(&Control {
            add: &[],
            copy: &[],
            seek: -130,
        })
        .unwrap();
    writer
        .write(&Control {
            add: &[],
            copy: &[],
            seek: i64::MAX,
        })
        .unwrap();
    writer
        .write(&Control {
            add: &[],
            copy: &[],
            seek: i64::MIN,
        })
        .unwrap();
    assert_eq!(writer.into_inner().len(), 346);

    assert_eq!(&encoded[..8], &HEADER);
    assert_eq!(&encoded[8..10], &[0xAC, 0x02]);
    assert!(encoded[10..310].iter().all(|&b| b == 0));
    assert_eq!(&encoded[310..314], &[0x01, 0x99, 0xAC, 0x02]);
    assert_eq!(&encoded[314..318], &[0x00, 0x00, 0xAB, 0x02]);
    assert_eq!(&encoded[318..322], &[0x00, 0x00, 0x83, 0x02]);
    assert_eq!(&encoded[322..324], &[0x00, 0x00]);
    assert_eq!(&encoded[324..334], &I64_MAX_VARINT);
    assert_eq!(&encoded[334..336], &[0x00, 0x00]);
    assert_eq!(&encoded[336..346], &I64_MIN_VARINT);

    // Multi-byte `add_len` and `seek` round-trip through `patch`.
    let old = vec![0x2A; 450];
    let mut valid = Vec::new();
    let mut w = Writer::new(&mut valid).unwrap();
    w.write(&Control {
        add: &zeros_300,
        copy: &[],
        seek: -150,
    })
    .unwrap();
    w.write(&Control {
        add: &[1u8; 150],
        copy: &[0x77],
        seek: 0,
    })
    .unwrap();
    let patched = patch(&old, &valid).unwrap();
    assert_eq!(patched.len(), 451);
    assert!(patched[..300].iter().all(|&b| b == 0x2A));
    assert!(patched[300..450].iter().all(|&b| b == 0x2B));
    assert_eq!(patched[450], 0x77);
}

#[test]
fn roundtrip_empty_identical_and_all_new() {
    assert_roundtrip(b"", b"");
    assert_roundtrip(b"x", b"x");
    assert_roundtrip(b"", b"brand new payload bytes");
    assert_roundtrip(b"discarded old payload bytes", b"");

    let repeated = vec![0xAA; 4096];
    assert_roundtrip(&repeated, &repeated);

    let zeros = vec![0x00; 1024];
    let ones = vec![0xFF; 1024];
    assert_roundtrip(&zeros, &ones);
    assert_roundtrip(&ones, &zeros);
}

#[test]
fn roundtrip_single_byte_edits_and_repetitive_inputs() {
    let base = b"The quick brown fox jumps over the lazy dog 0123456789!";
    for pos in [0, 1, base.len() / 2, base.len() - 1, base.len()] {
        let mut inserted = base.to_vec();
        inserted.insert(pos, 0xEE);
        assert_roundtrip(base, &inserted);
    }
    for pos in [0, 1, base.len() / 2, base.len() - 1] {
        let mut deleted = base.to_vec();
        deleted.remove(pos);
        assert_roundtrip(base, &deleted);

        let mut edited = base.to_vec();
        edited[pos] = edited[pos].wrapping_add(0x81);
        assert_roundtrip(base, &edited);
    }

    let tricky: &[&[u8]] = &[
        b"banana",
        b"mississippi",
        b"aaaaaa",
        b"abababab",
        b"abacabadabacaba",
        b"\x00\xFF\x00\xFF\x00\xFF",
    ];
    for &a in tricky {
        for &b in tricky {
            assert_roundtrip(a, b);
        }
    }
}

#[test]
fn roundtrip_shuffled_and_duplicated_blocks() {
    let mut rng = XorShift64::new(0x5EED_CAFE_1234_5678);
    let block_len = 512;
    let blocks: Vec<Vec<u8>> = (0..8).map(|_| rng.fill_bytes(block_len)).collect();
    let old: Vec<u8> = blocks.iter().flatten().copied().collect();

    let mut new = Vec::with_capacity(block_len * 10);
    for idx in [7, 2, 5, 0, 2, 6, 3, 1, 4, 7] {
        new.extend_from_slice(&blocks[idx]);
    }
    // Mutate a few bytes inside shuffled blocks to exercise non-zero differential runs.
    new[12] ^= 0xFF;
    new[block_len * 3 + 100] = new[block_len * 3 + 100].wrapping_sub(7);
    new[block_len * 8 + 511] = new[block_len * 8 + 511].wrapping_add(13);

    assert_roundtrip(&old, &new);
}

#[test]
fn roundtrip_large_pseudo_binary_256_kib() {
    const SIZE: usize = 256 * 1024;
    let mut rng = XorShift64::new(0xDEAD_BEEF_CAFE_BABE);
    let old = rng.fill_bytes(SIZE);

    let mut new = old.clone();
    // Scattered single-byte edits across the image.
    for _ in 0..200 {
        let idx = (rng.next_u64() as usize) % new.len();
        new[idx] = new[idx].wrapping_add((rng.next_u64() as u8) | 1);
    }
    // Delete a 1 KiB slice near the beginning, insert 2 KiB near the middle, duplicate a 4 KiB
    // tail slice near the front.
    new.drain(4096..5120);
    let inserted = rng.fill_bytes(2048);
    new.splice(120_000..120_000, inserted);
    let moved: Vec<u8> = old[SIZE - 4096..].to_vec();
    new.splice(20_000..20_000, moved);

    let delta = assert_roundtrip(&old, &new);
    // Stream through `SliceReader` with an unaligned buffer size.
    assert_eq!(read_all_slice(&delta, &old, 137).unwrap(), new);
    // Diffing a nearly-identical 256 KiB image should remain mostly differential zeros.
    let zero_count = delta.iter().filter(|&&b| b == 0).count();
    assert!(zero_count > SIZE / 2, "expected mostly zero diff bytes");
}

#[test]
fn chunked_diff_params_and_translator_api() {
    assert_eq!(DiffParams::new(0, None), Err(PatchError::InvalidParams));
    assert_eq!(DiffParams::new(1, Some(0)), Err(PatchError::InvalidParams));
    let params = DiffParams::new(4, Some(64)).unwrap();
    assert_eq!(params.sort_partitions(), 4);
    assert_eq!(params.scan_chunk_size(), Some(64));

    let mut rng = XorShift64::new(0x9E37_79B9_7F4A_7C15);
    let old = rng.fill_bytes(1000);
    let mut new = old.clone();
    new.splice(300..320, [0x11, 0x22, 0x33, 0x44]);

    let d1 = diff_with_params(&old, &new, &params).unwrap();
    assert_eq!(patch(&old, &d1).unwrap(), new);

    let mut d2 = Vec::new();
    diff_into(&old, &new, &mut d2).unwrap();
    assert_eq!(patch(&old, &d2).unwrap(), new);

    let mut d3 = Vec::new();
    diff_into_with_params(&old, &new, &params, &mut d3).unwrap();
    assert_eq!(d1, d3);

    // Manual `Translator` + `Writer` + `diff_matches` pipeline.
    let mut manual = Vec::new();
    let mut writer = Writer::new(&mut manual).unwrap();
    let mut translator = Translator::new(&old, &new, |c| writer.write(c));
    diff_matches(&old, &new, &DiffParams::default(), |m| {
        assert!(m.copy_start() <= m.copy_end);
        translator.translate(m)
    })
    .unwrap();
    translator.close().unwrap();
    assert_eq!(patch(&old, &manual).unwrap(), new);

    // Invalid `Match` bounds are rejected cleanly without panicking.
    let mut sink = Vec::new();
    let mut w = Writer::new(&mut sink).unwrap();
    let mut tr = Translator::new(b"abcd", b"1234", |c| w.write(c));
    let bad = [
        Match {
            add_old_start: 5,
            add_new_start: 0,
            add_length: 0,
            copy_end: 0,
        },
        Match {
            add_old_start: 3,
            add_new_start: 0,
            add_length: 2,
            copy_end: 2,
        },
        Match {
            add_old_start: 0,
            add_new_start: 3,
            add_length: 2,
            copy_end: 5,
        },
        Match {
            add_old_start: 0,
            add_new_start: 1,
            add_length: 2,
            copy_end: 2,
        },
        Match {
            add_old_start: 0,
            add_new_start: 0,
            add_length: 0,
            copy_end: 5,
        },
    ];
    for m in bad {
        assert_eq!(tr.translate(m), Err(PatchError::InvalidMatch));
    }
    tr.close().unwrap();
}

#[test]
fn rejects_bad_headers_truncations_and_varint_overflows() {
    for len in 0..HEADER_LEN {
        assert_eq!(patch(b"", &HEADER[..len]), Err(PatchError::UnexpectedEof));
        assert!(matches!(
            SliceReader::new(&HEADER[..len], b""),
            Err(PatchError::UnexpectedEof)
        ));
    }

    let bad_magic = [0x00, 0xB1, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00];
    assert_eq!(
        patch(b"", &bad_magic),
        Err(PatchError::WrongMagic {
            expected: MAGIC,
            actual: 0xB100,
        })
    );

    let bad_version = [0xDF, 0xB1, 0x00, 0x00, 0x01, 0x10, 0x00, 0x00];
    assert_eq!(
        patch(b"", &bad_version),
        Err(PatchError::WrongVersion {
            expected: VERSION,
            actual: 0x1001,
        })
    );

    // Exhaustive prefix truncation sweep across `WIRE_VEC_1`.
    for cut in 0..WIRE_VEC_1.len() {
        let prefix = &WIRE_VEC_1[..cut];
        match cut {
            8 => assert_eq!(patch(b"abcdef", prefix).unwrap(), b""),
            16 => assert_eq!(patch(b"abcdef", prefix).unwrap(), b"abXd!"),
            _ => assert_eq!(
                patch(b"abcdef", prefix),
                Err(PatchError::UnexpectedEof),
                "cut={cut}"
            ),
        }
    }

    // Mid-varint EOF (continuation bit set on final byte) in `add_len`, `copy_len`, and `seek`.
    assert_eq!(
        patch(b"abcd", &with_header(&[0x80])),
        Err(PatchError::UnexpectedEof)
    );
    assert_eq!(
        patch(b"abcd", &with_header(&[0x00, 0x80])),
        Err(PatchError::UnexpectedEof)
    );
    assert_eq!(
        patch(b"abcd", &with_header(&[0x00, 0x00, 0xFF, 0xFF])),
        Err(PatchError::UnexpectedEof)
    );

    // Overflowed 10th byte (`0x02` sets bit 64) and 11-byte unterminated varint.
    let overflow_10 = [0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x02];
    let overflow_11 = [0xFF; 11];
    assert_eq!(
        patch(b"abcd", &with_header(&overflow_10)),
        Err(PatchError::VarintOverflow)
    );
    assert_eq!(
        patch(b"abcd", &with_header(&overflow_11)),
        Err(PatchError::VarintOverflow)
    );
    let mut copy_overflow = Vec::new();
    copy_overflow.extend_from_slice(&[0x00]);
    copy_overflow.extend_from_slice(&overflow_10);
    assert_eq!(
        patch(b"abcd", &with_header(&copy_overflow)),
        Err(PatchError::VarintOverflow)
    );
    let mut seek_overflow = Vec::new();
    seek_overflow.extend_from_slice(&[0x00, 0x00]);
    seek_overflow.extend_from_slice(&overflow_10);
    assert_eq!(
        patch(b"abcd", &with_header(&seek_overflow)),
        Err(PatchError::VarintOverflow)
    );
}

#[test]
fn rejects_negative_seek_out_of_bounds_and_bombs() {
    // Negative seek below 0 (`seek = -1` -> `0x01`, `seek = i64::MIN`).
    assert_eq!(
        patch(b"abcd", &with_header(&[0x00, 0x00, 0x01])),
        Err(PatchError::SeekOutOfBounds)
    );
    assert_eq!(
        patch(b"abcd", &with_header(&[0x02, 0x00, 0x00, 0x00, 0x05])),
        Err(PatchError::SeekOutOfBounds)
    );
    let mut seek_min = Vec::new();
    seek_min.extend_from_slice(&[0x01, 0x00, 0x00]);
    seek_min.extend_from_slice(&I64_MIN_VARINT);
    assert_eq!(
        patch(b"abcd", &with_header(&seek_min)),
        Err(PatchError::SeekOutOfBounds)
    );

    // Seek past end of `old` (`old.len() == 4`, `seek = +5` -> `0x0A`, and `i64::MAX`).
    assert_eq!(
        patch(b"abcd", &with_header(&[0x00, 0x00, 0x0A])),
        Err(PatchError::SeekOutOfBounds)
    );
    let mut seek_max = Vec::new();
    seek_max.extend_from_slice(&[0x00, 0x00]);
    seek_max.extend_from_slice(&I64_MAX_VARINT);
    assert_eq!(
        patch(b"abcd", &with_header(&seek_max)),
        Err(PatchError::SeekOutOfBounds)
    );

    // Seeking to exact EOF of `old` (`+4` -> `0x08`) is allowed when followed by `add_len = 0`.
    assert_eq!(
        patch(b"abcd", &with_header(&[0x00, 0x00, 0x08, 0x00, 0x01, b'Z', 0x00])).unwrap(),
        b"Z"
    );

    // `add_len` exceeding `old.len()`.
    assert_eq!(
        patch(b"abcd", &with_header(&[0x05, 0, 0, 0, 0, 0, 0, 0])),
        Err(PatchError::OldOutOfBounds)
    );

    // `add_len = u64::MAX` and `copy_len = u64::MAX` bombs.
    let add_bomb = with_header(&U64_MAX_VARINT);
    assert_eq!(
        patch_with_limit(b"abcd", &add_bomb, 16),
        Err(PatchError::OutputLimitExceeded {
            needed: Some(u64::MAX),
            max: 16,
        })
    );
    assert!(matches!(
        patch(b"abcd", &add_bomb),
        Err(PatchError::OldOutOfBounds | PatchError::OutputLimitExceeded { .. })
    ));

    let mut copy_bomb_body = Vec::new();
    copy_bomb_body.extend_from_slice(&[0x00]);
    copy_bomb_body.extend_from_slice(&U64_MAX_VARINT);
    let copy_bomb = with_header(&copy_bomb_body);
    assert_eq!(
        patch_with_limit(b"abcd", &copy_bomb, 16),
        Err(PatchError::OutputLimitExceeded {
            needed: Some(u64::MAX),
            max: 16,
        })
    );

    // Cumulative `u64` overflow (`1 + u64::MAX`).
    let mut overflow_body = Vec::new();
    overflow_body.extend_from_slice(&[0x01, 0x00]);
    overflow_body.extend_from_slice(&U64_MAX_VARINT);
    assert_eq!(
        patch(b"abcd", &with_header(&overflow_body)),
        Err(PatchError::OutputLimitExceeded {
            needed: None,
            max: usize::MAX as u64,
        })
    );

    // `patch_into_with_limit` preserves caller's existing prefix on both success and error.
    let mut buf = b"prefix:".to_vec();
    let n = patch_into(b"abcdef", &WIRE_VEC_1, &mut buf).unwrap();
    assert_eq!(n, 7);
    assert_eq!(buf, b"prefix:abXd!ab");

    assert_eq!(
        patch_into_with_limit(b"abcdef", &WIRE_VEC_1, &mut buf, 6),
        Err(PatchError::OutputLimitExceeded {
            needed: Some(7),
            max: 6,
        })
    );
    assert_eq!(buf, b"prefix:abXd!ab");

    // `SliceReader` returns completed bytes first, defers the error to the next non-empty read,
    // and then enters the terminal failed state.
    let mut reader = SliceReader::with_limit(&WIRE_VEC_1, b"abcdef", 4).unwrap();
    let mut tmp = [0u8; 8];
    assert_eq!(reader.read(&mut []).unwrap(), 0);
    assert_eq!(reader.read(&mut tmp).unwrap(), 3);
    assert_eq!(&tmp[..3], b"abX");
    assert_eq!(reader.bytes_written(), 3);
    assert_eq!(reader.read(&mut []).unwrap(), 0);
    assert_eq!(
        reader.read(&mut tmp),
        Err(PatchError::OutputLimitExceeded {
            needed: Some(5),
            max: 4,
        })
    );
    assert_eq!(reader.read(&mut tmp), Err(PatchError::ReaderFailed));
    assert_eq!(reader.read(&mut []), Err(PatchError::ReaderFailed));
}

#[test]
fn translator_emits_initial_seek_for_nonzero_first_anchor() {
    let mut encoded = Vec::new();
    let mut writer = Writer::new(&mut encoded).unwrap();
    let mut tr = Translator::new(b"ab", b"b", |c| writer.write(c));
    tr.translate(Match { add_old_start: 1, add_new_start: 0, add_length: 1, copy_end: 1 })
        .unwrap();
    tr.close().unwrap();
    assert_eq!(encoded, with_header(&[0x00, 0x00, 0x02, 0x01, 0x00, 0x00, 0x00]));
    assert_eq!(patch(b"ab", &encoded).unwrap(), b"b");

    // Nonzero first anchor followed by a backward-seeking second match.
    let mut multi = Vec::new();
    let mut w2 = Writer::new(&mut multi).unwrap();
    let mut tr2 = Translator::new(b"abcdef", b"def!ab", |c| w2.write(c));
    tr2.translate(Match { add_old_start: 3, add_new_start: 0, add_length: 3, copy_end: 4 })
        .unwrap();
    tr2.translate(Match { add_old_start: 0, add_new_start: 4, add_length: 2, copy_end: 6 })
        .unwrap();
    tr2.close().unwrap();
    assert_eq!(patch(b"abcdef", &multi).unwrap(), b"def!ab");

    // Zero first anchor emits no redundant leading seek-only control.
    let mut zero = Vec::new();
    let mut w3 = Writer::new(&mut zero).unwrap();
    let mut tr3 = Translator::new(b"abcd", b"ab", |c| w3.write(c));
    tr3.translate(Match { add_old_start: 0, add_new_start: 0, add_length: 2, copy_end: 2 })
        .unwrap();
    tr3.close().unwrap();
    assert_eq!(zero, with_header(&[0x02, 0x00, 0x00, 0x00, 0x00]));
}

#[test]
fn diff_handles_adversarial_near_tied_repetitive_inputs() {
    const N: usize = 32_768;
    let mut old = vec![0u8; 2 * N];
    old[N - 1] = 1;
    let new = vec![0u8; N];
    assert_roundtrip(&old, &new);

    let mut old2 = vec![0u8; 2 * N + 1];
    old2[N - 1] = 1;
    old2[2 * N] = 2;
    let mut new2 = vec![0u8; N + 1];
    new2[N] = 3;
    assert_roundtrip(&old2, &new2);

    let mut old3 = vec![0u8; 16_000];
    let mut new3 = vec![0u8; 16_000];
    for base in (0..16_000).step_by(1000) {
        old3[base + 999] = 1;
        new3[base + 998] = 1;
    }
    assert_roundtrip(&old3, &new3);
}

#[cfg(feature = "std")]
mod std_tests {
    use std::io::{self, Cursor, Read, Seek, SeekFrom};

    use rune_patch::{Control, MAGIC, PatchError, Reader, VERSION, Writer, diff};

    use super::{HEADER, HEADER_LEN, U64_MAX_VARINT, WIRE_VEC_1, WIRE_VEC_2, XorShift64, with_header};

    /// Wraps a byte slice, returning `Interrupted` every other call and at most 1 byte at a time.
    struct FlakyOneByteReader<'a> {
        data: &'a [u8],
        pos: usize,
        interrupt_next: bool,
    }

    impl<'a> FlakyOneByteReader<'a> {
        fn new(data: &'a [u8]) -> Self {
            Self {
                data,
                pos: 0,
                interrupt_next: true,
            }
        }
    }

    impl Read for FlakyOneByteReader<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if buf.is_empty() {
                return Ok(0);
            }
            if self.interrupt_next {
                self.interrupt_next = false;
                return Err(io::Error::new(io::ErrorKind::Interrupted, "retry"));
            }
            self.interrupt_next = true;
            if self.pos >= self.data.len() {
                return Ok(0);
            }
            buf[0] = self.data[self.pos];
            self.pos += 1;
            Ok(1)
        }
    }

    fn downcast_patch_err(err: &io::Error) -> &PatchError {
        err.get_ref()
            .and_then(|inner| inner.downcast_ref::<PatchError>())
            .expect("expected wrapped PatchError")
    }

    #[test]
    fn streaming_reader_handles_interrupted_and_exact_consumption() {
        let mut reader =
            Reader::new(FlakyOneByteReader::new(&WIRE_VEC_1), Cursor::new(b"abcdef")).unwrap();
        let mut out = Vec::new();
        let mut buf = [0u8; 2];
        assert_eq!(reader.read(&mut []).unwrap(), 0);
        loop {
            let n = reader.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }
        assert_eq!(out, b"abXd!ab");
        assert_eq!(reader.bytes_written(), 7);
        assert_eq!(reader.read(&mut buf).unwrap(), 0);
        let (flaky, _) = reader.into_inner();
        assert_eq!(flaky.pos, WIRE_VEC_1.len());

        // `Reader` stops strictly at `take(payload_size)` boundary (as `rune-update` relies on).
        let mut combined = WIRE_VEC_2.to_vec();
        combined.extend_from_slice(b"TRAILING");
        let mut cursor = Cursor::new(combined);
        let mut limited = (&mut cursor).take(WIRE_VEC_2.len() as u64);
        let old2 = [0x00, 0xFF, 0x80, 0x7F];
        let mut r2 = Reader::new(&mut limited, Cursor::new(&old2)).unwrap();
        let mut out2 = Vec::new();
        r2.read_to_end(&mut out2).unwrap();
        drop(r2);
        assert_eq!(out2, [0xFF, 0x7F, 0x80, 0x42, 0x00]);
        assert_eq!(limited.limit(), 0);
        assert_eq!(cursor.position() as usize, WIRE_VEC_2.len());
    }

    #[test]
    fn streaming_reader_roundtrips_256_kib_with_small_chunks() {
        let mut rng = XorShift64::new(0x1357_9BDF_2468_ACE0);
        let old = rng.fill_bytes(256 * 1024);
        let mut new = old.clone();
        new.splice(10_000..10_500, rng.fill_bytes(1500));
        new.splice(200_000..200_000, rng.fill_bytes(3000));

        let delta = diff(&old, &new).unwrap();
        let mut reader =
            Reader::with_limit(Cursor::new(&delta), Cursor::new(&old), new.len() as u64).unwrap();
        let mut out = Vec::with_capacity(new.len());
        let mut chunk = [0u8; 73];
        loop {
            let n = reader.read(&mut chunk).unwrap();
            if n == 0 {
                break;
            }
            out.extend_from_slice(&chunk[..n]);
        }
        assert_eq!(out, new);
        assert_eq!(reader.bytes_written(), new.len() as u64);
    }

    #[test]
    fn streaming_reader_rejects_corrupt_streams_and_poisons_state() {
        let err = Reader::new(Cursor::new(&HEADER[..HEADER_LEN - 1]), Cursor::new(b""))
            .err()
            .unwrap();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
        assert_eq!(*downcast_patch_err(&err), PatchError::UnexpectedEof);

        let bad_magic = [0x11, 0x22, 0x33, 0x44, 0x00, 0x10, 0x00, 0x00];
        let err = Reader::new(Cursor::new(&bad_magic), Cursor::new(b""))
            .err()
            .unwrap();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert_eq!(
            *downcast_patch_err(&err),
            PatchError::WrongMagic {
                expected: MAGIC,
                actual: 0x4433_2211,
            }
        );

        let bad_ver = [0xDF, 0xB1, 0x00, 0x00, 0x99, 0x00, 0x00, 0x00];
        let err = Reader::new(Cursor::new(&bad_ver), Cursor::new(b""))
            .err()
            .unwrap();
        assert_eq!(
            *downcast_patch_err(&err),
            PatchError::WrongVersion {
                expected: VERSION,
                actual: 0x99,
            }
        );

        // Bomb rejected on `Reader::with_limit` without reading missing payload bytes.
        let bomb = with_header(&U64_MAX_VARINT);
        let mut reader = Reader::with_limit(Cursor::new(&bomb), Cursor::new(b"abcd"), 32).unwrap();
        let mut buf = [0u8; 8];
        let err = reader.read(&mut buf).unwrap_err();
        assert_eq!(
            *downcast_patch_err(&err),
            PatchError::OutputLimitExceeded {
                needed: Some(u64::MAX),
                max: 32,
            }
        );
        // Subsequent poll fails with `ReaderFailed`.
        let err2 = reader.read(&mut buf).unwrap_err();
        assert_eq!(*downcast_patch_err(&err2), PatchError::ReaderFailed);

        // Negative seek and OOB seek rejected cleanly.
        let neg = with_header(&[0x00, 0x00, 0x01]);
        let mut r_neg = Reader::new(Cursor::new(&neg), Cursor::new(b"abcd")).unwrap();
        let err = r_neg.read(&mut buf).unwrap_err();
        assert_eq!(*downcast_patch_err(&err), PatchError::SeekOutOfBounds);

        let past = with_header(&[0x00, 0x00, 0x0A]);
        let mut r_past = Reader::new(Cursor::new(&past), Cursor::new(b"abcd")).unwrap();
        let err = r_past.read(&mut buf).unwrap_err();
        assert_eq!(*downcast_patch_err(&err), PatchError::SeekOutOfBounds);

        // Mid-varint EOF is not treated as clean end-of-stream.
        let mid_varint = with_header(&[0x80]);
        let mut r_mid = Reader::new(Cursor::new(&mid_varint), Cursor::new(b"abcd")).unwrap();
        let err = r_mid.read(&mut buf).unwrap_err();
        assert_eq!(*downcast_patch_err(&err), PatchError::UnexpectedEof);

        // `old` `add_len` exceeding remaining base length.
        let oob_add = with_header(&[0x05, 0, 0, 0, 0, 0, 0, 0]);
        let mut r_oob = Reader::new(Cursor::new(&oob_add), Cursor::new(b"abcd")).unwrap();
        let err = r_oob.read(&mut buf).unwrap_err();
        assert_eq!(*downcast_patch_err(&err), PatchError::OldOutOfBounds);

        // `PatchError::Display` formats cleanly across variants.
        assert!(!format!("{}", PatchError::OutOfMemory).is_empty());
        assert!(!format!("{}", PatchError::InputTooLarge).is_empty());
    }

    #[test]
    fn streaming_reader_returns_completed_progress_before_error() {
        // Limit exceeded after emitting 3 `add` bytes of `WIRE_VEC_1`.
        let mut r = Reader::with_limit(Cursor::new(&WIRE_VEC_1), Cursor::new(b"abcdef"), 4).unwrap();
        let mut buf = [0u8; 8];
        assert_eq!(r.read(&mut buf).unwrap(), 3);
        assert_eq!(&buf[..3], b"abX");
        assert_eq!(r.bytes_written(), 3);
        assert_eq!(r.read(&mut []).unwrap(), 0);
        let err = r.read(&mut buf).unwrap_err();
        assert_eq!(
            *downcast_patch_err(&err),
            PatchError::OutputLimitExceeded { needed: Some(5), max: 4 }
        );
        assert_eq!(*downcast_patch_err(&r.read(&mut buf).unwrap_err()), PatchError::ReaderFailed);

        // Out-of-bounds negative seek after emitting 3 `add` bytes (`seek = -10` -> `19`).
        let bad_seek = with_header(&[0x03, 0x00, 0x00, 0x00, 0x00, 19]);
        let mut r2 = Reader::new(Cursor::new(&bad_seek), Cursor::new(b"abcdef")).unwrap();
        assert_eq!(r2.read(&mut buf).unwrap(), 3);
        assert_eq!(&buf[..3], b"abc");
        assert_eq!(*downcast_patch_err(&r2.read(&mut buf).unwrap_err()), PatchError::SeekOutOfBounds);
        assert_eq!(*downcast_patch_err(&r2.read(&mut buf).unwrap_err()), PatchError::ReaderFailed);

        // Truncated `copy` payload after yielding 2 literal bytes.
        let trunc_copy = with_header(&[0x00, 0x05, b'h', b'i']);
        let mut r3 = Reader::new(Cursor::new(&trunc_copy), Cursor::new(b"")).unwrap();
        assert_eq!(r3.read(&mut buf).unwrap(), 2);
        assert_eq!(&buf[..2], b"hi");
        assert_eq!(*downcast_patch_err(&r3.read(&mut buf).unwrap_err()), PatchError::UnexpectedEof);
    }

    struct WouldBlockReader<'a> {
        data: &'a [u8],
        pos: usize,
        tick: usize,
    }

    impl Read for WouldBlockReader<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if buf.is_empty() {
                return Ok(0);
            }
            if self.pos < HEADER_LEN {
                let take = (HEADER_LEN - self.pos).min(buf.len());
                buf[..take].copy_from_slice(&self.data[self.pos..self.pos + take]);
                self.pos += take;
                return Ok(take);
            }
            self.tick += 1;
            match self.tick % 3 {
                1 => Err(io::Error::new(io::ErrorKind::WouldBlock, "wait")),
                2 => Err(io::Error::new(io::ErrorKind::Interrupted, "retry")),
                _ if self.pos >= self.data.len() => Ok(0),
                _ => {
                    buf[0] = self.data[self.pos];
                    self.pos += 1;
                    Ok(1)
                }
            }
        }
    }

    struct FlakySeekBase<'a> {
        inner: Cursor<&'a [u8]>,
        init_interrupts: usize,
        read_block_next: bool,
        post_seek_events: Vec<io::ErrorKind>,
        post_seeks: Vec<SeekFrom>,
    }

    impl Read for FlakySeekBase<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if buf.is_empty() {
                return Ok(0);
            }
            if self.read_block_next {
                self.read_block_next = false;
                return Err(io::Error::new(io::ErrorKind::WouldBlock, "base wait"));
            }
            self.read_block_next = true;
            let mut one = [0u8; 1];
            let n = self.inner.read(&mut one)?;
            if n == 1 {
                buf[0] = one[0];
            }
            Ok(n)
        }
    }

    impl Seek for FlakySeekBase<'_> {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            if self.init_interrupts > 0 {
                self.init_interrupts -= 1;
                return Err(io::Error::new(io::ErrorKind::Interrupted, "init seek"));
            }
            if self.post_seeks.len() >= 3 && matches!(pos, SeekFrom::Start(_)) {
                if let Some(kind) = self.post_seek_events.pop() {
                    return Err(io::Error::new(kind, "flaky seek"));
                }
            }
            self.post_seeks.push(pos);
            self.inner.seek(pos)
        }
    }

    #[test]
    fn streaming_reader_resumes_wouldblock_and_retries_interrupted_seek() {
        let old: Vec<u8> = (0u8..130).collect();
        let diff1 = [1u8; 130];
        let diff2 = [2u8; 20];
        let mut encoded = Vec::new();
        let mut w = Writer::new(&mut encoded).unwrap();
        w.write(&Control { add: &diff1, copy: b"HELLO", seek: -130 }).unwrap();
        w.write(&Control { add: &diff2, copy: b"END", seek: 0 }).unwrap();

        let base = FlakySeekBase {
            inner: Cursor::new(old.as_slice()),
            init_interrupts: 2,
            read_block_next: true,
            post_seek_events: vec![io::ErrorKind::WouldBlock, io::ErrorKind::Interrupted],
            post_seeks: Vec::new(),
        };
        let patch_reader = WouldBlockReader { data: &encoded, pos: 0, tick: 0 };
        let mut reader = Reader::new(patch_reader, base).unwrap();

        let sizes = [17usize, 2, 11, 1, 5, 13, 3];
        let mut out = Vec::new();
        let mut blocks = 0usize;
        let mut step = 0usize;
        let mut scratch = [0u8; 17];
        loop {
            let cap = sizes[step % sizes.len()];
            step += 1;
            match reader.read(&mut scratch[..cap]) {
                Ok(0) => break,
                Ok(n) => out.extend_from_slice(&scratch[..n]),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => blocks += 1,
                Err(e) => panic!("unexpected error: {e}"),
            }
        }
        let mut want: Vec<u8> = (1u8..=130).collect();
        want.extend_from_slice(b"HELLO");
        want.extend(2u8..22);
        want.extend_from_slice(b"END");
        assert_eq!(out, want);
        assert_eq!(reader.bytes_written(), want.len() as u64);
        assert!(blocks > 100);
        let (_, base) = reader.into_inner();
        assert!(base.post_seek_events.is_empty());
        assert_eq!(base.post_seeks[3..], [SeekFrom::Start(0)]);
    }
}
