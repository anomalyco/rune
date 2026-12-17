//! RFC 8032 Section 7.1 test vectors and strict malleability / canonicality rejection tests for
//! [`super`].

#![forbid(unsafe_code)]

use super::{L_U64, bytes_to_u64x4, u64x4_to_bytes, verify_strict};

fn decode_hex<const N: usize>(hex: &str) -> [u8; N] {
    assert_eq!(hex.len(), N * 2);
    let mut out = [0u8; N];
    let bytes = hex.as_bytes();
    for i in 0..N {
        let hi = (bytes[i * 2] as char).to_digit(16).expect("hex digit") as u8;
        let lo = (bytes[i * 2 + 1] as char).to_digit(16).expect("hex digit") as u8;
        out[i] = (hi << 4) | lo;
    }
    out
}

fn decode_hex_vec(hex: &str) -> Vec<u8> {
    assert_eq!(hex.len() % 2, 0);
    let bytes = hex.as_bytes();
    (0..hex.len() / 2)
        .map(|i| {
            let hi = (bytes[i * 2] as char).to_digit(16).expect("hex digit") as u8;
            let lo = (bytes[i * 2 + 1] as char).to_digit(16).expect("hex digit") as u8;
            (hi << 4) | lo
        })
        .collect()
}

const RFC_VECTORS: &[(&str, &str, &str, &str, &str)] = &[
    (
        "RFC 8032 §7.1 TEST 1",
        "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60",
        "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
        "",
        "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155\
         5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b",
    ),
    (
        "RFC 8032 §7.1 TEST 2",
        "4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb",
        "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c",
        "72",
        "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da\
         085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00",
    ),
    (
        "RFC 8032 §7.1 TEST 3",
        "c5aa8df43f9f837bedb7442f31dcb7b166d38535076f094b85ce3a2e0b4458f7",
        "fc51cd8e6218a1a38da47ed00230f0580816ed13ba3303ac5deb911548908025",
        "af82",
        "6291d657deec24024827e69c3abe01a30ce548a284743a445e3680d7db5ac3ac\
         18ff9b538d16f290ae67f760984dc6594a7c15e9716ed28dc027beceea1ec40a",
    ),
    (
        "RFC 8032 §7.1 TEST SHA(abc)",
        "833fe62409237b9d62ec77587520911e9a759cec1d19755b7da901b96dca3d42",
        "ec172b93ad5e563bf4932c70e1245034c35467ef2efd4d64ebf819683467e2bf",
        "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a\
         2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f",
        "dc2a4459e7369633a52b1bf277839a00201009a3efbf3ecb69bea2186c26b589\
         09351fc9ac90b3ecfdfbc7c66431e0303dca179c138ac17ad9bef1177331a704",
    ),
];

/// All 8 canonical points in the Edwards25519 small-order torsion subgroup.
const TORSION_POINTS: &[&str] = &[
    "0000000000000000000000000000000000000000000000000000000000000000",
    "0000000000000000000000000000000000000000000000000000000000000080",
    "0100000000000000000000000000000000000000000000000000000000000000",
    "26e8958fc2b227b045c3f489f2ef98f0d5dfac05d3c63339b13802886d53fc05",
    "26e8958fc2b227b045c3f489f2ef98f0d5dfac05d3c63339b13802886d53fc85",
    "c7176a703d4dd84fba3c0b760d10670f2a2053fa2c39ccc64ec7fd7792ac037a",
    "c7176a703d4dd84fba3c0b760d10670f2a2053fa2c39ccc64ec7fd7792ac03fa",
    "ecffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f",
];

#[test]
fn rfc8032_section_7_1_verify_vectors() {
    for &(name, _sk, pk_hex, msg_hex, sig_hex) in RFC_VECTORS {
        let pk = decode_hex::<32>(pk_hex);
        let msg = decode_hex_vec(msg_hex);
        let sig = decode_hex::<64>(sig_hex);
        assert!(verify_strict(&pk, &msg, &sig), "{name} must verify");

        // Wrong message must fail.
        let mut bad_msg = msg.clone();
        bad_msg.push(0x00);
        assert!(
            !verify_strict(&pk, &bad_msg, &sig),
            "{name} wrong message must fail"
        );
    }
}

#[test]
fn rejects_flipped_bits_in_key_and_signature() {
    let (_, _, pk_hex, msg_hex, sig_hex) = RFC_VECTORS[2];
    let pk = decode_hex::<32>(pk_hex);
    let msg = decode_hex_vec(msg_hex);
    let sig = decode_hex::<64>(sig_hex);

    for byte_idx in [0, 1, 15, 31, 32, 47, 63] {
        for mask in [0x01u8, 0x80u8] {
            let mut bad_sig = sig;
            bad_sig[byte_idx] ^= mask;
            assert!(
                !verify_strict(&pk, &msg, &bad_sig),
                "sig flip at byte {byte_idx} mask {mask:#x} must fail"
            );
        }
    }
    for byte_idx in [0, 15, 31] {
        let mut bad_pk = pk;
        bad_pk[byte_idx] ^= 0x01;
        assert!(
            !verify_strict(&bad_pk, &msg, &sig),
            "pk flip at byte {byte_idx} must fail"
        );
    }
}

#[test]
fn rejects_non_canonical_scalars_and_s_plus_l_malleability() {
    let (_, _, pk_hex, msg_hex, sig_hex) = RFC_VECTORS[0];
    let pk = decode_hex::<32>(pk_hex);
    let msg = decode_hex_vec(msg_hex);
    let sig = decode_hex::<64>(sig_hex);

    // S = S + L (classic Ed25519 signature malleability).
    let mut s_orig = [0u8; 32];
    s_orig.copy_from_slice(&sig[32..]);
    let s_limbs = bytes_to_u64x4(&s_orig);
    let mut sum = [0u64; 4];
    let mut carry = 0u64;
    for i in 0..4 {
        let (t, c1) = s_limbs[i].overflowing_add(L_U64[i]);
        let (v, c2) = t.overflowing_add(carry);
        sum[i] = v;
        carry = u64::from(c1 | c2);
    }
    assert_eq!(carry, 0);
    let mut malleable = sig;
    malleable[32..].copy_from_slice(&u64x4_to_bytes(sum));
    assert!(!verify_strict(&pk, &msg, &malleable), "S + L must fail");

    // S == L, S == L + 1, and S == 2^256 - 1.
    let mut s_eq_l = sig;
    s_eq_l[32..].copy_from_slice(&u64x4_to_bytes(L_U64));
    assert!(!verify_strict(&pk, &msg, &s_eq_l), "S == L must fail");

    let mut l_plus_1 = L_U64;
    l_plus_1[0] += 1;
    let mut s_gt_l = sig;
    s_gt_l[32..].copy_from_slice(&u64x4_to_bytes(l_plus_1));
    assert!(!verify_strict(&pk, &msg, &s_gt_l), "S == L + 1 must fail");

    let mut s_max = sig;
    s_max[32..].fill(0xff);
    assert!(!verify_strict(&pk, &msg, &s_max), "S == MAX must fail");
}

#[test]
fn rejects_all_small_order_torsion_points_for_a_and_r() {
    let (_, _, pk_hex, _, _) = RFC_VECTORS[0];
    let valid_pk = decode_hex::<32>(pk_hex);
    let zero_s = [0u8; 32];

    for t_hex in TORSION_POINTS {
        let t = decode_hex::<32>(t_hex);
        let mut sig = [0u8; 64];
        sig[..32].copy_from_slice(&t);
        sig[32..].copy_from_slice(&zero_s);
        // Under cofactored verification, [8]([0]B) == [8](T + [k]T) == O would pass!
        assert!(
            !verify_strict(&t, b"anything", &sig),
            "torsion key+R {t_hex} must fail"
        );
        assert!(
            !verify_strict(&t, b"anything", &[0u8; 64]),
            "torsion key {t_hex} must fail"
        );
        assert!(
            !verify_strict(&valid_pk, b"anything", &sig),
            "torsion R {t_hex} must fail"
        );
    }

    // Identity A = (0, 1), R = (0, 1), S = 0 satisfies [0]B == O + [k]O uncofactored too;
    // strict mode MUST reject it because A and R are small-order.
    let mut id_sig = [0u8; 64];
    id_sig[0] = 1;
    let mut id_pk = [0u8; 32];
    id_pk[0] = 1;
    assert!(!verify_strict(&id_pk, b"", &id_sig));
}

#[test]
fn rejects_non_canonical_point_encodings() {
    let (_, _, pk_hex, _, sig_hex) = RFC_VECTORS[0];
    let valid_pk = decode_hex::<32>(pk_hex);
    let valid_sig = decode_hex::<64>(sig_hex);

    // y == p (0xed, 0xff..0x7f), y == p + 1, y == 2^255 - 1, and x == 0 with sign bit 1.
    let bad_points = [
        "edffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f",
        "eeffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f",
        "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f",
        "0100000000000000000000000000000000000000000000000000000000000080",
        "ecffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
    ];
    for hex in bad_points {
        let pt = decode_hex::<32>(hex);
        assert!(
            super::Point::decompress_strict(&pt).is_none(),
            "non-canonical point {hex} must fail decompression"
        );
        assert!(!verify_strict(&pt, b"", &valid_sig));
        let mut bad_sig = valid_sig;
        bad_sig[..32].copy_from_slice(&pt);
        assert!(!verify_strict(&valid_pk, b"", &bad_sig));
    }
}

#[cfg(feature = "ed25519-sign")]
#[test]
fn rfc8032_section_7_1_sign_and_derive_vectors() {
    use super::{public_key_from_secret, sign_message};

    for &(name, sk_hex, pk_hex, msg_hex, sig_hex) in RFC_VECTORS {
        let sk = decode_hex::<32>(sk_hex);
        let expected_pk = decode_hex::<32>(pk_hex);
        let msg = decode_hex_vec(msg_hex);
        let expected_sig = decode_hex::<64>(sig_hex);

        let pk = public_key_from_secret(&sk);
        assert_eq!(pk, expected_pk, "{name} public key mismatch");
        let sig = sign_message(&sk, &msg);
        assert_eq!(sig, expected_sig, "{name} signature mismatch");
        assert!(verify_strict(&pk, &msg, &sig), "{name} roundtrip failed");
    }
}
