//! RFC 4648 conformance, strict validation, and buffer-boundary tests for `rune-base64`.

use rune_base64::{
    DecodeError, EncodeSliceError, Engine, STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD,
    decoded_len_estimate, encoded_len,
};

const STD_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const URL_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

const ALL_ENGINES: [(Engine, &[u8; 64], bool); 4] = [
    (STANDARD, STD_ALPHABET, true),
    (STANDARD_NO_PAD, STD_ALPHABET, false),
    (URL_SAFE, URL_ALPHABET, true),
    (URL_SAFE_NO_PAD, URL_ALPHABET, false),
];

#[test]
fn rfc4648_section10_vectors_all_engines() {
    let vectors: [(&[u8], &str, &str); 7] = [
        (b"", "", ""),
        (b"f", "Zg==", "Zg"),
        (b"fo", "Zm8=", "Zm8"),
        (b"foo", "Zm9v", "Zm9v"),
        (b"foob", "Zm9vYg==", "Zm9vYg"),
        (b"fooba", "Zm9vYmE=", "Zm9vYmE"),
        (b"foobar", "Zm9vYmFy", "Zm9vYmFy"),
    ];

    for (engine, _, padded) in ALL_ENGINES {
        for (raw, expected_pad, expected_nopad) in vectors {
            let expected = if padded { expected_pad } else { expected_nopad };
            assert_eq!(engine.encoded_len(raw.len()), Some(expected.len()));
            assert_eq!(engine.encode(raw), expected);

            let mut appended = String::from("prefix:");
            engine.encode_string(raw, &mut appended);
            assert_eq!(appended, format!("prefix:{expected}"));

            let mut slice_buf = vec![0xAAu8; expected.len() + 2];
            let written = engine
                .encode_slice(raw, &mut slice_buf)
                .expect("encode_slice fits");
            assert_eq!(written, expected.len());
            assert_eq!(&slice_buf[..written], expected.as_bytes());
            assert_eq!(&slice_buf[written..], &[0xAA, 0xAA]);

            assert!(engine.decoded_len_estimate(expected.len()) >= raw.len());
            assert_eq!(engine.decode(expected).expect("decode valid"), raw);

            let mut out_vec = vec![0x55u8];
            engine
                .decode_vec(expected, &mut out_vec)
                .expect("decode_vec valid");
            assert_eq!(out_vec[0], 0x55);
            assert_eq!(&out_vec[1..], raw);

            let mut dec_buf = vec![0xCCu8; raw.len() + 2];
            let dec_written = engine
                .decode_slice(expected, &mut dec_buf)
                .expect("decode_slice fits");
            assert_eq!(dec_written, raw.len());
            assert_eq!(&dec_buf[..dec_written], raw);
            assert_eq!(&dec_buf[dec_written..], &[0xCC, 0xCC]);
        }
    }
}

#[test]
fn standard_and_url_safe_alphabets_differ_on_62_and_63() {
    let cases: [(&[u8], &str, &str, &str, &str); 5] = [
        (&[0xFB, 0xEF, 0xBE], "++++", "++++", "----", "----"),
        (&[0xFF, 0xFF, 0xFF], "////", "////", "____", "____"),
        (&[0xFB, 0xFF], "+/8=", "+/8", "-_8=", "-_8"),
        (&[0xFF, 0xEF], "/+8=", "/+8", "_-8=", "_-8"),
        (&[0xFB], "+w==", "+w", "-w==", "-w"),
    ];

    for (raw, std_p, std_np, url_p, url_np) in cases {
        assert_eq!(STANDARD.encode(raw), std_p);
        assert_eq!(STANDARD_NO_PAD.encode(raw), std_np);
        assert_eq!(URL_SAFE.encode(raw), url_p);
        assert_eq!(URL_SAFE_NO_PAD.encode(raw), url_np);

        assert_eq!(STANDARD.decode(std_p), Ok(raw.to_vec()));
        assert_eq!(STANDARD_NO_PAD.decode(std_np), Ok(raw.to_vec()));
        assert_eq!(URL_SAFE.decode(url_p), Ok(raw.to_vec()));
        assert_eq!(URL_SAFE_NO_PAD.decode(url_np), Ok(raw.to_vec()));
    }

    assert_eq!(STANDARD.decode("----"), Err(DecodeError::InvalidByte(0, b'-')));
    assert_eq!(STANDARD.decode("____"), Err(DecodeError::InvalidByte(0, b'_')));
    assert_eq!(
        STANDARD_NO_PAD.decode("AA-_"),
        Err(DecodeError::InvalidByte(2, b'-'))
    );
    assert_eq!(URL_SAFE.decode("++++"), Err(DecodeError::InvalidByte(0, b'+')));
    assert_eq!(URL_SAFE.decode("////"), Err(DecodeError::InvalidByte(0, b'/')));
    assert_eq!(
        URL_SAFE_NO_PAD.decode("AA+/"),
        Err(DecodeError::InvalidByte(2, b'+'))
    );
}

#[test]
fn rejects_non_canonical_trailing_bits_exhaustively() {
    for (engine, alphabet, padded) in ALL_ENGINES {
        for (idx, &sym) in alphabet.iter().enumerate() {
            // 2-symbol tail: low 4 bits must be zero.
            let mut two = vec![b'A', sym];
            if padded {
                two.extend_from_slice(b"==");
            }
            if (idx & 0x0F) == 0 {
                assert_eq!(engine.decode(&two), Ok(vec![(idx >> 4) as u8]));
            } else {
                assert_eq!(
                    engine.decode(&two),
                    Err(DecodeError::InvalidLastSymbol(1, sym))
                );
            }

            // Same 2-symbol tail after one full quad checks offset accounting.
            let mut two_prefixed = b"AAAA".to_vec();
            two_prefixed.extend_from_slice(&two);
            if (idx & 0x0F) != 0 {
                assert_eq!(
                    engine.decode(&two_prefixed),
                    Err(DecodeError::InvalidLastSymbol(5, sym))
                );
            }

            // 3-symbol tail: low 2 bits must be zero.
            let mut three = vec![b'A', b'A', sym];
            if padded {
                three.push(b'=');
            }
            if (idx & 0x03) == 0 {
                assert_eq!(engine.decode(&three), Ok(vec![0, (idx >> 2) as u8]));
            } else {
                assert_eq!(
                    engine.decode(&three),
                    Err(DecodeError::InvalidLastSymbol(2, sym))
                );
            }

            // Same 3-symbol tail after one full quad checks offset accounting.
            let mut three_prefixed = b"AAAA".to_vec();
            three_prefixed.extend_from_slice(&three);
            if (idx & 0x03) != 0 {
                assert_eq!(
                    engine.decode(&three_prefixed),
                    Err(DecodeError::InvalidLastSymbol(6, sym))
                );
            }
        }
    }
}

#[test]
fn rejects_bad_padding_and_invalid_lengths() {
    for engine in [STANDARD, URL_SAFE] {
        for bad_pad in ["Zg", "Zm8", "Zg=", "Zg===", "Zg====", "Zm9v=", "Zm9v==", "=", "==", "==="]
        {
            assert_eq!(
                engine.decode(bad_pad),
                Err(DecodeError::InvalidPadding),
                "padded engine should reject {bad_pad:?}"
            );
        }
        assert_eq!(engine.decode("=AAA"), Err(DecodeError::InvalidByte(0, b'=')));
        assert_eq!(engine.decode("A=AA"), Err(DecodeError::InvalidByte(1, b'=')));
        assert_eq!(engine.decode("AA=A"), Err(DecodeError::InvalidByte(2, b'=')));
        assert_eq!(engine.decode("A==="), Err(DecodeError::InvalidByte(1, b'=')));
        assert_eq!(engine.decode("===="), Err(DecodeError::InvalidByte(0, b'=')));
        assert_eq!(
            engine.decode("AAAA===="),
            Err(DecodeError::InvalidByte(4, b'='))
        );
        assert_eq!(
            engine.decode("Zg==Zg=="),
            Err(DecodeError::InvalidByte(2, b'='))
        );
        assert_eq!(
            engine.decode("Zm8=Zg=="),
            Err(DecodeError::InvalidByte(3, b'='))
        );
        assert_eq!(engine.decode("AA=!"), Err(DecodeError::InvalidByte(2, b'=')));
        assert_eq!(engine.decode("!A=="), Err(DecodeError::InvalidByte(0, b'!')));
        assert_eq!(engine.decode("A!=="), Err(DecodeError::InvalidByte(1, b'!')));
        assert_eq!(engine.decode("AA!="), Err(DecodeError::InvalidByte(2, b'!')));
        assert_eq!(engine.decode("AAA!"), Err(DecodeError::InvalidByte(3, b'!')));
        assert_eq!(engine.decode("A"), Err(DecodeError::InvalidLength(1)));
        assert_eq!(engine.decode("AAAAA"), Err(DecodeError::InvalidLength(5)));
    }

    for engine in [STANDARD_NO_PAD, URL_SAFE_NO_PAD] {
        for bad_pad in ["Zg==", "Zg=", "Zm8=", "=", "==", "Zm9v="] {
            assert_eq!(
                engine.decode(bad_pad),
                Err(DecodeError::InvalidPadding),
                "unpadded engine should reject {bad_pad:?}"
            );
        }
        assert_eq!(engine.decode("=AAA"), Err(DecodeError::InvalidByte(0, b'=')));
        assert_eq!(
            engine.decode("Zg==Zg"),
            Err(DecodeError::InvalidByte(2, b'='))
        );
        assert_eq!(engine.decode("A"), Err(DecodeError::InvalidLength(1)));
        assert_eq!(engine.decode("AAAAA"), Err(DecodeError::InvalidLength(5)));
    }
}

#[test]
fn rejects_whitespace_everywhere() {
    let whitespaces = [b' ', b'\t', b'\n', b'\r', 0x0B, 0x0C];
    for (engine, _, padded) in ALL_ENGINES {
        let base = if padded { "Zg==" } else { "Zg" };
        for ws in whitespaces {
            let mut leading = vec![ws];
            leading.extend_from_slice(base.as_bytes());
            assert!(engine.decode(&leading).is_err());

            let mut trailing = base.as_bytes().to_vec();
            trailing.push(ws);
            assert!(engine.decode(&trailing).is_err());

            let middle = [b'A', ws, b'A', b'A'];
            assert_eq!(engine.decode(middle), Err(DecodeError::InvalidByte(1, ws)));
        }
    }
}

#[test]
fn rejects_every_non_alphabet_byte() {
    for (engine, alphabet, padded) in ALL_ENGINES {
        for byte in 0u8..=255 {
            let input = [b'A', b'A', b'A', byte];
            let res = engine.decode(input);
            if alphabet.contains(&byte) || (padded && byte == b'=') {
                assert!(res.is_ok(), "expected byte 0x{byte:02x} to be accepted");
            } else if !padded && byte == b'=' {
                assert_eq!(res, Err(DecodeError::InvalidPadding));
            } else {
                assert_eq!(res, Err(DecodeError::InvalidByte(3, byte)));
            }
        }
    }
}

#[test]
fn round_trips_all_256_bytes_and_multi_chunk_inputs() {
    let all_bytes: Vec<u8> = (0u8..=255).collect();
    let large: Vec<u8> = (0..2050usize)
        .map(|i| ((i.wrapping_mul(131).wrapping_add(17)) & 0xFF) as u8)
        .collect();

    for (engine, _, padded) in ALL_ENGINES {
        for b in 0u8..=255 {
            let enc = engine.encode([b]);
            assert_eq!(engine.decode(&enc), Ok(vec![b]));
        }

        let enc_all = engine.encode(&all_bytes);
        assert_eq!(enc_all.len(), if padded { 344 } else { 342 });
        assert_eq!(engine.decode(&enc_all), Ok(all_bytes.clone()));

        for len in 0..=64 {
            let slice = &all_bytes[..len];
            let enc = engine.encode(slice);
            assert_eq!(engine.decode(&enc), Ok(slice.to_vec()));
        }

        // Crosses the 768-byte internal stack chunk boundary used by encode_string.
        for len in [767usize, 768, 769, 770, 1536, 2050] {
            let slice = &large[..len];
            let enc = engine.encode(slice);
            let mut enc_str = String::new();
            engine.encode_string(slice, &mut enc_str);
            assert_eq!(enc, enc_str);

            let mut enc_buf = vec![0u8; enc.len()];
            assert_eq!(engine.encode_slice(slice, &mut enc_buf), Ok(enc.len()));
            assert_eq!(enc_buf, enc.as_bytes());

            let dec = engine.decode(&enc).expect("large decode succeeds");
            assert_eq!(dec, slice);

            let mut dec_vec = Vec::new();
            assert_eq!(engine.decode_vec(&enc, &mut dec_vec), Ok(()));
            assert_eq!(dec_vec, slice);

            let mut dec_buf = vec![0u8; len];
            assert_eq!(engine.decode_slice(&enc, &mut dec_buf), Ok(len));
            assert_eq!(dec_buf, slice);
        }
    }
}

#[test]
fn decode_vec_preserves_existing_prefix_on_error() {
    let original = [1u8, 2, 3];
    for (engine, _, _) in ALL_ENGINES {
        for bad in ["AAAA!!!!", "A", "AAAA=", "AB=="] {
            let mut buf = original.to_vec();
            assert!(engine.decode_vec(bad, &mut buf).is_err());
            assert_eq!(buf, original);
        }
    }
}

#[test]
fn slice_too_small_errors() {
    let raw = b"01234567";
    for (engine, _, _) in ALL_ENGINES {
        for len in 0..=raw.len() {
            let input = &raw[..len];
            let enc = engine.encode(input);

            for cap in 0..enc.len() {
                let mut out = vec![0u8; cap];
                assert_eq!(
                    engine.encode_slice(input, &mut out),
                    Err(EncodeSliceError::OutputSliceTooSmall)
                );
            }
            let mut exact_enc = vec![0u8; enc.len()];
            assert_eq!(engine.encode_slice(input, &mut exact_enc), Ok(enc.len()));
            assert_eq!(exact_enc, enc.as_bytes());

            for cap in 0..len {
                let mut out = vec![0u8; cap];
                assert_eq!(
                    engine.decode_slice(&enc, &mut out),
                    Err(DecodeError::OutputSliceTooSmall)
                );
            }
            let mut exact_dec = vec![0u8; len];
            assert_eq!(engine.decode_slice(&enc, &mut exact_dec), Ok(len));
            assert_eq!(exact_dec, input);
        }
    }
}

#[test]
fn length_helpers_and_overflow_bounds() {
    assert_eq!(encoded_len(0, true), Some(0));
    assert_eq!(encoded_len(0, false), Some(0));
    assert_eq!(encoded_len(1, true), Some(4));
    assert_eq!(encoded_len(1, false), Some(2));
    assert_eq!(encoded_len(2, true), Some(4));
    assert_eq!(encoded_len(2, false), Some(3));
    assert_eq!(encoded_len(3, true), Some(4));
    assert_eq!(encoded_len(3, false), Some(4));
    assert_eq!(encoded_len(4, true), Some(8));
    assert_eq!(encoded_len(4, false), Some(6));

    let max_aligned = (usize::MAX / 4) * 3;
    assert_eq!(encoded_len(max_aligned, true), Some(usize::MAX - 3));
    assert_eq!(encoded_len(max_aligned, false), Some(usize::MAX - 3));
    assert_eq!(encoded_len(max_aligned + 1, true), None);
    assert_eq!(encoded_len(max_aligned + 1, false), Some(usize::MAX - 1));
    assert_eq!(encoded_len(max_aligned + 2, true), None);
    assert_eq!(encoded_len(max_aligned + 2, false), Some(usize::MAX));
    assert_eq!(encoded_len(max_aligned + 3, true), None);
    assert_eq!(encoded_len(max_aligned + 3, false), None);
    assert_eq!(encoded_len(usize::MAX, true), None);
    assert_eq!(encoded_len(usize::MAX, false), None);

    assert_eq!(decoded_len_estimate(0), 0);
    assert_eq!(decoded_len_estimate(1), 1);
    assert_eq!(decoded_len_estimate(2), 1);
    assert_eq!(decoded_len_estimate(3), 2);
    assert_eq!(decoded_len_estimate(4), 3);
    assert!(decoded_len_estimate(usize::MAX) < usize::MAX);
}

#[test]
fn caller_as_ref_and_error_traits() {
    fn assert_error<E: std::error::Error + Send + Sync + Copy + Eq>(err: E) {
        assert!(!err.to_string().is_empty());
    }

    let key = [0x42u8; 32];
    let encoded_arr = STANDARD.encode(key);
    let encoded_ref = STANDARD.encode(&key);
    assert_eq!(encoded_arr, encoded_ref);
    assert_eq!(STANDARD.decode(&encoded_arr), Ok(key.to_vec()));
    assert_eq!(STANDARD.decode(encoded_arr.as_str()), Ok(key.to_vec()));

    assert_error(DecodeError::InvalidByte(0, b'!'));
    assert_error(DecodeError::InvalidLength(1));
    assert_error(DecodeError::InvalidLastSymbol(1, b'R'));
    assert_error(DecodeError::InvalidPadding);
    assert_error(DecodeError::OutputSliceTooSmall);
    assert_error(DecodeError::OutOfMemory);
    assert_error(EncodeSliceError::OutputSliceTooSmall);
}

#[test]
fn round_trips_across_stack_chunk_and_unroll_boundaries() {
    let data: Vec<u8> = (0..520usize)
        .map(|i| ((i.wrapping_mul(197).wrapping_add(53)) & 0xFF) as u8)
        .collect();
    let extra_lens = [383usize, 384, 385, 511, 512, 513];

    for (engine, _, _) in ALL_ENGINES {
        for len in (0..=270usize).chain(extra_lens) {
            let slice = &data[..len];
            let enc = engine.encode(slice);
            assert_eq!(engine.encoded_len(len), Some(enc.len()));

            let mut enc_str = String::from("p:");
            engine.encode_string(slice, &mut enc_str);
            assert_eq!(&enc_str[..2], "p:");
            assert_eq!(&enc_str[2..], enc.as_str());

            let mut enc_buf = vec![0xA5u8; enc.len() + 3];
            assert_eq!(engine.encode_slice(slice, &mut enc_buf), Ok(enc.len()));
            assert_eq!(&enc_buf[..enc.len()], enc.as_bytes());
            assert_eq!(&enc_buf[enc.len()..], &[0xA5, 0xA5, 0xA5]);

            assert_eq!(engine.decode(&enc).as_deref(), Ok(slice));

            let mut dec_vec = vec![0x11u8, 0x22u8];
            assert_eq!(engine.decode_vec(&enc, &mut dec_vec), Ok(()));
            assert_eq!(&dec_vec[..2], &[0x11, 0x22]);
            assert_eq!(&dec_vec[2..], slice);

            let mut dec_buf = vec![0x5Au8; len + 3];
            assert_eq!(engine.decode_slice(&enc, &mut dec_buf), Ok(len));
            assert_eq!(&dec_buf[..len], slice);
            assert_eq!(&dec_buf[len..], &[0x5A, 0x5A, 0x5A]);
        }
    }
}

#[test]
fn exhaustive_12_bit_pair_lut_and_decode_lanes() {
    for (engine, alphabet, padded) in ALL_ENGINES {
        let zero_sym = alphabet[0];
        for pair in 0u16..4096 {
            let expected = [
                alphabet[(pair >> 6) as usize],
                alphabet[(pair & 0x3F) as usize],
            ];
            let hi0 = (pair >> 4) as u8;
            let hi1 = ((pair & 0x0F) << 4) as u8;
            let lo1 = (pair >> 8) as u8;
            let lo2 = (pair & 0xFF) as u8;

            // Covers p0 (bytes 0..2) and p3 (bytes 6..8) of the 6->8 fast loop.
            let raw_outer = [hi0, hi1, 0, 0, lo1, lo2];
            let enc_outer = engine.encode(raw_outer);
            assert_eq!(
                enc_outer.as_bytes(),
                &[
                    expected[0],
                    expected[1],
                    zero_sym,
                    zero_sym,
                    zero_sym,
                    zero_sym,
                    expected[0],
                    expected[1],
                ]
            );
            assert_eq!(engine.decode(&enc_outer), Ok(raw_outer.to_vec()));

            // Covers p1 (bytes 2..4) and p2 (bytes 4..6) of the 6->8 fast loop.
            let raw_inner = [0, lo1, lo2, hi0, hi1, 0];
            let enc_inner = engine.encode(raw_inner);
            assert_eq!(
                enc_inner.as_bytes(),
                &[
                    zero_sym,
                    zero_sym,
                    expected[0],
                    expected[1],
                    expected[0],
                    expected[1],
                    zero_sym,
                    zero_sym,
                ]
            );
            assert_eq!(engine.decode(&enc_inner), Ok(raw_inner.to_vec()));

            // Covers the trailing 3->4 single-triple path.
            let raw_triple = [hi0, hi1, 0];
            let enc_triple = engine.encode(raw_triple);
            assert_eq!(
                enc_triple.as_bytes(),
                &[expected[0], expected[1], zero_sym, zero_sym]
            );
            assert_eq!(engine.decode(&enc_triple), Ok(raw_triple.to_vec()));
        }

        // Exact 1-byte remainder encoding for all 256 bytes.
        for b0 in 0u8..=255 {
            let c0 = alphabet[usize::from(b0 >> 2)];
            let c1 = alphabet[usize::from((b0 & 0x03) << 4)];
            let buf = [c0, c1, b'=', b'='];
            let expected = if padded { &buf[..4] } else { &buf[..2] };
            let enc = engine.encode([b0]);
            assert_eq!(enc.as_bytes(), expected);
            assert_eq!(engine.decode(&enc), Ok(vec![b0]));
        }

        // Exact 2-byte remainder encoding across sampled b0 and all b1 values.
        for b0 in (0u8..=255).step_by(17) {
            for b1 in 0u8..=255 {
                let c0 = alphabet[usize::from(b0 >> 2)];
                let c1 = alphabet[usize::from(((b0 & 0x03) << 4) | (b1 >> 4))];
                let c2 = alphabet[usize::from((b1 & 0x0F) << 2)];
                let buf = [c0, c1, c2, b'='];
                let expected = if padded { &buf[..4] } else { &buf[..3] };
                let enc = engine.encode([b0, b1]);
                assert_eq!(enc.as_bytes(), expected);
                assert_eq!(engine.decode(&enc), Ok(vec![b0, b1]));
            }
        }

        // Exhaustive byte validation across all 8 lanes of the 2-quad fast loop.
        for lane in 0..8usize {
            for byte in 0u8..=255 {
                let mut input = [b'A'; 8];
                input[lane] = byte;
                let res = engine.decode(input);
                if alphabet.contains(&byte) || (padded && lane == 7 && byte == b'=') {
                    assert!(res.is_ok(), "expected lane {lane} byte 0x{byte:02x} ok");
                } else if !padded && lane == 7 && byte == b'=' {
                    assert_eq!(res, Err(DecodeError::InvalidPadding));
                } else {
                    assert_eq!(res, Err(DecodeError::InvalidByte(lane, byte)));
                }
            }
        }
    }
}

#[test]
fn rejects_invalid_bytes_and_tails_across_chunk_boundaries() {
    let prefix = [0xDEu8, 0xAD];
    let offsets = [
        0usize, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 252, 253, 254, 255, 256, 257, 258, 259, 260,
        261, 262, 263, 264, 265, 266, 267, 268, 269, 270,
    ];

    for (engine, _, padded) in ALL_ENGINES {
        for pos in offsets {
            for bad in [b'!', b'=', b' ', b'\n', 0x80u8, 0xFFu8] {
                let mut input = vec![b'A'; 272];
                input[pos] = bad;
                assert_eq!(engine.decode(&input), Err(DecodeError::InvalidByte(pos, bad)));

                let mut out_vec = prefix.to_vec();
                assert_eq!(
                    engine.decode_vec(&input, &mut out_vec),
                    Err(DecodeError::InvalidByte(pos, bad))
                );
                assert_eq!(out_vec, prefix);

                let mut out_slice = vec![0u8; 204];
                assert_eq!(
                    engine.decode_slice(&input, &mut out_slice),
                    Err(DecodeError::InvalidByte(pos, bad))
                );
            }
        }

        // Trailing single-quad path (`256 + 8 + 4 = 268`) and last-byte errors.
        for bad in [b'!', b' ', 0x80u8, 0xFFu8] {
            for pos in 264..=267usize {
                let mut input = vec![b'A'; 268];
                input[pos] = bad;
                assert_eq!(engine.decode(&input), Err(DecodeError::InvalidByte(pos, bad)));
            }
            let mut input272 = vec![b'A'; 272];
            input272[271] = bad;
            assert_eq!(
                engine.decode(&input272),
                Err(DecodeError::InvalidByte(271, bad))
            );
        }

        // Invalid padding and mixed-padding edge cases.
        assert_eq!(engine.decode("AB=C"), Err(DecodeError::InvalidByte(2, b'=')));
        if padded {
            assert_eq!(engine.decode("A=B="), Err(DecodeError::InvalidByte(1, b'=')));
        } else {
            assert_eq!(engine.decode("A=B="), Err(DecodeError::InvalidPadding));
        }

        // Non-canonical trailing bits and invalid-byte precedence past 256 + 8 and 256 + 12 bytes.
        for base_len in [264usize, 268usize] {
            let mut two_nc = vec![b'A'; base_len];
            two_nc.extend_from_slice(if padded { b"AB==" } else { b"AB" });
            assert_eq!(
                engine.decode(&two_nc),
                Err(DecodeError::InvalidLastSymbol(base_len + 1, b'B'))
            );
            let mut rollback = prefix.to_vec();
            assert_eq!(
                engine.decode_vec(&two_nc, &mut rollback),
                Err(DecodeError::InvalidLastSymbol(base_len + 1, b'B'))
            );
            assert_eq!(rollback, prefix);

            let mut three_nc = vec![b'A'; base_len];
            three_nc.extend_from_slice(if padded { b"AAB=" } else { b"AAB" });
            assert_eq!(
                engine.decode(&three_nc),
                Err(DecodeError::InvalidLastSymbol(base_len + 2, b'B'))
            );

            // Invalid byte precedes non-canonical trailing bits in the same tail.
            let mut two_bad = vec![b'A'; base_len];
            two_bad.extend_from_slice(if padded { b"!B==" } else { b"!B" });
            assert_eq!(
                engine.decode(&two_bad),
                Err(DecodeError::InvalidByte(base_len, b'!'))
            );

            let mut three_bad = vec![b'A'; base_len];
            three_bad.extend_from_slice(if padded { b"A!B=" } else { b"A!B" });
            assert_eq!(
                engine.decode(&three_bad),
                Err(DecodeError::InvalidByte(base_len + 1, b'!'))
            );
        }
    }

    let engines = [STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD];
    for (i, a) in engines.iter().enumerate() {
        for (j, b) in engines.iter().enumerate() {
            assert_eq!(a == b, i == j);
        }
    }
}
