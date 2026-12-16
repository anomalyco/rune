//! Official FIPS 180-4 SHA-256/SHA-512, RFC 4231 HMAC-SHA256/512, and RFC 5869 HKDF test vectors,
//! plus block-boundary, incremental-chunking, reset, and constant-time equality tests.

use rune_sha::{
    HKDF_SHA256_MAX_LEN, HKDF_SHA512_MAX_LEN, HkdfInvalidLength, HmacSha256, HmacSha512, Sha256,
    Sha512, constant_time_eq, hex_lower_32, hex_lower_64, hex_lower_into, hkdf_expand,
    hkdf_expand_sha512, hkdf_extract, hkdf_extract_sha512, hmac_sha256, hmac_sha512, sha256,
    sha512,
};

fn to_hex(bytes: &[u8]) -> String {
    let mut buf = vec![0u8; bytes.len() * 2];
    hex_lower_into(bytes, &mut buf).to_owned()
}

#[test]
fn sha256_and_sha512_fips_180_4_vectors() {
    let msg_448 = b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq";
    let msg_896 = b"abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmnhijklmno\
                    ijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu";
    let vectors: &[(&[u8], &str, &str)] = &[
        (
            b"",
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            "cf83e1357eefb8bdf1542850d66d8007d620e4050b5715dc83f4a921d36ce9ce\
             47d0d13c5d85f2b0ff8318d2877eec2f63b931bd47417a81a538327af927da3e",
        ),
        (
            b"abc",
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a\
             2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f",
        ),
        (
            msg_448,
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1",
            "204a8fc6dda82f0a0ced7beb8e08a41657c16ef468b228a8279be331a703c335\
             96fd15c13b1b07f9aa1d3bea57789ca031ad85c7a71dd70354ec631238ca3445",
        ),
        (
            msg_896,
            "cf5b16a778af8380036ce59e7b0492370b249b11e8f07a51afac45037afee9d1",
            "8e959b75dae313da8cf4f72814fc143f8f7779c6eb9f7fa17299aeadb6889018\
             501d289e4900f7e4331b99dec4b5433ac7d329eeb6dd26545e96e55b874be909",
        ),
    ];

    for &(input, want_256, want_512) in vectors {
        assert_eq!(to_hex(&sha256(input)), want_256);
        assert_eq!(to_hex(&Sha256::digest(input)), want_256);
        assert_eq!(to_hex(&sha512(input)), want_512);
        assert_eq!(to_hex(&Sha512::digest(input)), want_512);
    }
}

#[test]
fn sha256_and_sha512_million_a() {
    let million = vec![b'a'; 1_000_000];
    let want_256 = "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0";
    let want_512 = "e718483d0ce769644e2e42c7bc15b4638e1f98b13b2044285632a803afa973eb\
                    de0ff244877ea60a4cb0432ce577c31beb009c5c2c49aa2e4eadb217ad8cc09b";

    assert_eq!(to_hex(&sha256(&million)), want_256);
    assert_eq!(to_hex(&sha512(&million)), want_512);

    // Stream in 1,000-byte chunks to match FIPS 180-4 repetition without extra allocation.
    let mut h256 = Sha256::new();
    let mut h512 = Sha512::new();
    for chunk in million.chunks(1000) {
        h256.update(chunk);
        h512.update(chunk);
    }
    assert_eq!(to_hex(&h256.finalize()), want_256);
    assert_eq!(to_hex(&h512.finalize()), want_512);
}

#[test]
fn sha256_and_sha512_block_boundaries() {
    let cases: &[(usize, &str, &str)] = &[
        (
            55,
            "9f4390f8d30c2dd92ec9f095b65e2b9ae9b0a925a5258e241c9f1e910f734318",
            "b0220c772cbf6c1822e2cb38a437d0e1d58772417a4bbb21c961364f8b6143e0\
             5aa6316dca8d1d7b19e16448419076395f6086cb55101fbd6d5497b148e1745f",
        ),
        (
            56,
            "b35439a4ac6f0948b6d6f9e3c6af0f5f590ce20f1bde7090ef7970686ec6738a",
            "962b64aae357d2a4fee3ded8b539bdc9d325081822b0bfc55583133aab44f18b\
             afe11d72a7ae16c79ce2ba620ae2242d5144809161945f1367f41b3972e26e04",
        ),
        (
            63,
            "7d3e74a05d7db15bce4ad9ec0658ea98e3f06eeecf16b4c6fff2da457ddc2f34",
            "c1b0f5c6d3b03dfe4a2602e67242f54e344090b66e01100a469b129f583f016c\
             7e27dddeaa438393dcc7ec54b0b57c9ba7af007f9b56db5f6fb677d972a31362",
        ),
        (
            64,
            "ffe054fe7ae0cb6dc65c3af9b61d5209f439851db43d0ba5997337df154668eb",
            "01d35c10c6c38c2dcf48f7eebb3235fb5ad74a65ec4cd016e2354c637a8fb49b\
             695ef3c1d6f7ae4cd74d78cc9c9bcac9d4f23a73019998a7f73038a5c9b2dbde",
        ),
        (
            111,
            "6374f73208854473827f6f6a3f43b1f53eaa3b82c21c1a6d69a2110b2a79baad",
            "fa9121c7b32b9e01733d034cfc78cbf67f926c7ed83e82200ef8681819692176\
             0b4beff48404df811b953828274461673c68d04e297b0eb7b2b4d60fc6b566a2",
        ),
        (
            112,
            "f54353008a2553262ecdc4a34749563ba0950e8b0fc8652780b0a614b99683c1",
            "c01d080efd492776a1c43bd23dd99d0a2e626d481e16782e75d54c2503b5dc32\
             bd05f0f1ba33e568b88fd2d970929b719ecbb152f58f130a407c8830604b70ca",
        ),
        (
            127,
            "c57e9278af78fa3cab38667bef4ce29d783787a2f731d4e12200270f0c32320a",
            "828613968b501dc00a97e08c73b118aa8876c26b8aac93df128502ab360f91ba\
             b50a51e088769a5c1eff4782ace147dce3642554199876374291f5d921629502",
        ),
        (
            128,
            "6836cf13bac400e9105071cd6af47084dfacad4e5e302c94bfed24e013afb73e",
            "b73d1929aa615934e61a871596b3f3b33359f42b8175602e89f7e06e5f658a24\
             3667807ed300314b95cacdd579f3e33abdfbe351909519a846d465c59582f321",
        ),
    ];

    for &(len, want_256, want_512) in cases {
        let input = vec![b'a'; len];
        assert_eq!(to_hex(&sha256(&input)), want_256, "sha256 len={len}");
        assert_eq!(to_hex(&sha512(&input)), want_512, "sha512 len={len}");
    }
}

#[test]
fn sha_incremental_chunking_clone_and_reset() {
    let data: Vec<u8> = (0u16..523).map(|i| ((i * 73 + 19) & 0xff) as u8).collect();
    let expected_256 = sha256(&data);
    let expected_512 = sha512(&data);

    let mut reuse_256 = Sha256::default();
    let mut reuse_512 = Sha512::default();
    for step in [1, 2, 3, 7, 13, 31, 55, 56, 63, 64, 65, 111, 112, 127, 128, 129, 257] {
        reuse_256.update(b"");
        reuse_512.update(b"");
        for chunk in data.chunks(step) {
            reuse_256.update(chunk);
            reuse_256.update(b"");
            reuse_512.update(chunk);
            reuse_512.update(b"");
        }
        assert_eq!(reuse_256.finalize_reset(), expected_256, "sha256 step={step}");
        assert_eq!(reuse_512.finalize_reset(), expected_512, "sha512 step={step}");
    }

    // `reset()` discards prior input cleanly, including across block boundaries.
    reuse_256.update(&data[..100]);
    reuse_256.reset();
    reuse_256.update(b"abc");
    assert_eq!(reuse_256.finalize(), sha256(b"abc"));

    reuse_512.update(&data[..200]);
    reuse_512.reset();
    reuse_512.update(b"abc");
    assert_eq!(reuse_512.finalize(), sha512(b"abc"));

    // `clone()`, `chain_update()`, and owned-array/Vec `AsRef<[u8]>` inputs (e.g. Ed25519).
    let arr = [0x42u8; 32];
    let vec_in = data.clone();
    let base_256 = Sha256::new().chain_update(arr);
    let cloned_256 = base_256.clone().chain_update(&vec_in).finalize();
    let mut combined = Vec::from(arr);
    combined.extend_from_slice(&data);
    assert_eq!(cloned_256, Sha256::digest(&combined));
    assert_eq!(base_256.finalize(), sha256(&arr));

    let base_512 = Sha512::new().chain_update(arr);
    let cloned_512: [u8; 64] = base_512.clone().chain_update(vec_in).finalize();
    assert_eq!(cloned_512, <[u8; 64]>::from(Sha512::digest(&combined)));
    assert_eq!(base_512.finalize(), sha512(&arr));
}

#[test]
fn hmac_rfc_4231_vectors() {
    let k1 = [0x0bu8; 20];
    let k3 = [0xaau8; 20];
    let d3 = [0xddu8; 50];
    let k4: [u8; 25] = core::array::from_fn(|i| (i + 1) as u8);
    let d4 = [0xcdu8; 50];
    let k5 = [0x0cu8; 20];
    let k67 = [0xaau8; 131];

    let vectors: &[(&[u8], &[u8], &str, &str)] = &[
        (
            &k1,
            b"Hi There",
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7",
            "87aa7cdea5ef619d4ff0b4241a1d6cb02379f4e2ce4ec2787ad0b30545e17cde\
             daa833b7d6b8a702038b274eaea3f4e4be9d914eeb61f1702e696c203a126854",
        ),
        (
            b"Jefe",
            b"what do ya want for nothing?",
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843",
            "164b7a7bfcf819e2e395fbe73b56e0a387bd64222e831fd610270cd7ea250554\
             9758bf75c05a994a6d034f65f8f0e6fdcaeab1a34d4a6b4b636e070a38bce737",
        ),
        (
            &k3,
            &d3,
            "773ea91e36800e46854db8ebd09181a72959098b3ef8c122d9635514ced565fe",
            "fa73b0089d56a284efb0f0756c890be9b1b5dbdd8ee81a3655f83e33b2279d39\
             bf3e848279a722c806b485a47e67c807b946a337bee8942674278859e13292fb",
        ),
        (
            &k4,
            &d4,
            "82558a389a443c0ea4cc819899f2083a85f0faa3e578f8077a2e3ff46729665b",
            "b0ba465637458c6990e5a8c5f61d4af7e576d97ff94b872de76f8050361ee3db\
             a91ca5c11aa25eb4d679275cc5788063a5f19741120c4f2de2adebeb10a298dd",
        ),
        (
            &k5,
            b"Test With Truncation",
            "a3b6167473100ee06e0c796c2955552bfa6f7c0a6a8aef8b93f860aab0cd20c5",
            "415fad6271580a531d4179bc891d87a650188707922a4fbb36663a1eb16da008\
             711c5b50ddd0fc235084eb9d3364a1454fb2ef67cd1d29fe6773068ea266e96b",
        ),
        (
            &k67,
            b"Test Using Larger Than Block-Size Key - Hash Key First",
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54",
            "80b24263c7c1a3ebb71493c1dd7be8b49b46d1f41b4aeec1121b013783f8f352\
             6b56d037e05f2598bd0fd2215d6a1e5295e64f73f63f0aec8b915a985d786598",
        ),
        (
            &k67,
            b"This is a test using a larger than block-size key and a larger than \
              block-size data. The key needs to be hashed before being used by the HMAC algorithm.",
            "9b09ffa71b942fcb27635fbcd5b0e944bfdc63644f0713938a7f51535c3a35e2",
            "e37b6a775dc87dbaa4dfa9f96e5e3ffddebd71f8867289865df5a32d20cdc944\
             b6022cac3c4982b10d5eeb55c3e4de15134676fb6de0446065c97440fa8c6a58",
        ),
    ];

    for (idx, &(key, data, want_256, want_512)) in vectors.iter().enumerate() {
        let tag_256 = hmac_sha256(key, data);
        let tag_512 = hmac_sha512(key, data);
        assert_eq!(to_hex(&tag_256), want_256, "rfc4231 sha256 tc={}", idx + 1);
        assert_eq!(tag_256, HmacSha256::mac(key, data));
        assert_eq!(to_hex(&tag_512), want_512, "rfc4231 sha512 tc={}", idx + 1);
        assert_eq!(tag_512, HmacSha512::mac(key, data));

        // Streamed update + constant-time verify (accepts exact, rejects tampered and truncated).
        let base_256 = HmacSha256::new(key);
        let mut s256 = base_256.clone();
        for chunk in data.chunks(5) {
            s256.update(chunk);
        }
        assert!(s256.clone().verify(&tag_256));
        assert!(!s256.clone().verify(&tag_256[..16]));
        let mut bad_256 = tag_256;
        bad_256[31] ^= 1;
        assert!(!s256.verify(&bad_256));

        let mut s512 = HmacSha512::new(key);
        for chunk in data.chunks(11) {
            s512 = s512.chain_update(chunk);
        }
        assert!(s512.clone().verify(&tag_512));
        let mut bad_512 = tag_512;
        bad_512[0] ^= 0x80;
        assert!(!s512.verify(&bad_512));
    }

    // Exact block-size boundary (RFC 2104): <= block pads with zeros; > block hashes key first.
    assert_eq!(hmac_sha256(b"", b"msg"), hmac_sha256(&[0u8; 64], b"msg"));
    let k65 = [0x5au8; 65];
    assert_eq!(hmac_sha256(&k65, b"msg"), hmac_sha256(&sha256(&k65), b"msg"));
    assert_eq!(hmac_sha512(b"", b"msg"), hmac_sha512(&[0u8; 128], b"msg"));
    let k129 = [0x5au8; 129];
    assert_eq!(hmac_sha512(&k129, b"msg"), hmac_sha512(&sha512(&k129), b"msg"));
}

#[test]
fn hkdf_rfc_5869_and_sha512_vectors() {
    // RFC 5869 Appendix A.1 (basic SHA-256).
    let ikm1 = [0x0bu8; 22];
    let salt1: [u8; 13] = core::array::from_fn(|i| i as u8);
    let info1: [u8; 10] = core::array::from_fn(|i| 0xf0 + i as u8);
    let prk1 = hkdf_extract(&salt1, &ikm1);
    assert_eq!(to_hex(&prk1), "077709362c2e32df0ddc3f0dc47bba6390b6c73bb50f9c3122ec844ad7c2b3e5");
    let mut okm1 = [0u8; 42];
    hkdf_expand(&prk1, &info1, &mut okm1).unwrap();
    assert_eq!(
        to_hex(&okm1),
        "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865"
    );

    // RFC 5869 Appendix A.2 (longer inputs/outputs, SHA-256).
    let ikm2: [u8; 80] = core::array::from_fn(|i| i as u8);
    let salt2: [u8; 80] = core::array::from_fn(|i| 0x60 + i as u8);
    let info2: [u8; 80] = core::array::from_fn(|i| 0xb0 + i as u8);
    let prk2 = hkdf_extract(&salt2, &ikm2);
    assert_eq!(to_hex(&prk2), "06a6b88c5853361a06104c9ceb35b45cef760014904671014a193f40c15fc244");
    let mut okm2 = [0u8; 82];
    hkdf_expand(&prk2, &info2, &mut okm2).unwrap();
    assert_eq!(
        to_hex(&okm2),
        "b11e398dc80327a1c8e7f78c596a49344f012eda2d4efad8a050cc4c19afa97c\
         59045a99cac7827271cb41c65e590e09da3275600c2f09b8367793a9aca3db71\
         cc30c58179ec3e87c14c01d5c1f3434f1d87"
    );

    // RFC 5869 Appendix A.3 (zero-length salt/info, SHA-256).
    let prk3 = hkdf_extract(b"", &ikm1);
    assert_eq!(prk3, hkdf_extract(&[0u8; 32], &ikm1));
    assert_eq!(to_hex(&prk3), "19ef24a32c717b167f33a91d6f648bdf96596776afdb6377ac434c1c293ccb04");
    let mut okm3 = [0u8; 42];
    hkdf_expand(&prk3, b"", &mut okm3).unwrap();
    assert_eq!(
        to_hex(&okm3),
        "8da4e775a563c18f715f802a063c5a31b8a11f5c5ee1879ec3454e5f3c738d2d9d201395faa4b61a96c8"
    );

    // HKDF-SHA512 vectors.
    let prk5_1 = hkdf_extract_sha512(&salt1, &ikm1);
    assert_eq!(
        to_hex(&prk5_1),
        "665799823737ded04a88e47e54a5890bb2c3d247c7a4254a8e61350723590a26\
         c36238127d8661b88cf80ef802d57e2f7cebcf1e00e083848be19929c61b4237"
    );
    let mut okm5_1 = [0u8; 42];
    hkdf_expand_sha512(&prk5_1, &info1, &mut okm5_1).unwrap();
    assert_eq!(
        to_hex(&okm5_1),
        "832390086cda71fb47625bb5ceb168e4c8e26a1a16ed34d9fc7fe92c1481579338da362cb8d9f925d7cb"
    );

    let prk5_2 = hkdf_extract_sha512(b"", &ikm1);
    assert_eq!(prk5_2, hkdf_extract_sha512(&[0u8; 64], &ikm1));
    assert_eq!(
        to_hex(&prk5_2),
        "fd200c4987ac491313bd4a2a13287121247239e11c9ef82802044b66ef357e5b\
         194498d0682611382348572a7b1611de54764094286320578a863f36562b0df6"
    );
    let mut okm5_2 = [0u8; 100];
    hkdf_expand_sha512(&prk5_2, b"", &mut okm5_2).unwrap();
    assert_eq!(
        to_hex(&okm5_2),
        "f5fa02b18298a72a8c23898a8703472c6eb179dc204c03425c970e3b164bf90f\
         ff22d04836d0e2343bacc4e7cb6045faaa698e0e3b3eb91331306def1db8319e\
         8a699b5ee45ab993847dc4df75bde023692c8c0710a67a55123f10a8b2d8327f9eb138da"
    );

    // Short PRKs (< HashLen) are rejected per RFC 5869 Section 2.3, even for empty `okm`.
    let mut empty = [];
    assert_eq!(hkdf_expand(&[0u8; 31], b"", &mut empty), Err(HkdfInvalidLength));
    assert_eq!(hkdf_expand(&[0u8; 31], b"", &mut okm1), Err(HkdfInvalidLength));
    assert_eq!(hkdf_expand_sha512(&[0u8; 63], b"", &mut empty), Err(HkdfInvalidLength));
    assert_eq!(hkdf_expand_sha512(&[0u8; 63], b"", &mut okm5_1), Err(HkdfInvalidLength));

    // Empty, exact-max, and over-max expansion bounds.
    hkdf_expand(&prk1, b"info", &mut empty).unwrap();
    hkdf_expand_sha512(&prk5_1, b"info", &mut empty).unwrap();

    let mut max256 = vec![0u8; HKDF_SHA256_MAX_LEN];
    hkdf_expand(&prk1, b"", &mut max256).unwrap();
    let mut over256 = vec![0u8; HKDF_SHA256_MAX_LEN + 1];
    assert_eq!(hkdf_expand(&prk1, b"", &mut over256), Err(HkdfInvalidLength));

    let mut max512 = vec![0u8; HKDF_SHA512_MAX_LEN];
    hkdf_expand_sha512(&prk5_1, b"", &mut max512).unwrap();
    let mut over512 = vec![0u8; HKDF_SHA512_MAX_LEN + 1];
    assert_eq!(hkdf_expand_sha512(&prk5_1, b"", &mut over512), Err(HkdfInvalidLength));
    assert!(!HkdfInvalidLength.to_string().is_empty());
}

#[test]
fn constant_time_eq_hex_and_redacted_debug() {
    assert!(constant_time_eq(b"", b""));
    assert!(constant_time_eq(b"digest-value", b"digest-value"));
    assert!(!constant_time_eq(b"aigest-value", b"digest-value"));
    assert!(!constant_time_eq(b"digesx-value", b"digest-value"));
    assert!(!constant_time_eq(b"digest-valuz", b"digest-value"));
    assert!(!constant_time_eq(b"short", b"shorter"));
    assert!(!constant_time_eq(b"", b"\x00"));

    let d256 = sha256(b"abc");
    let d512 = sha512(b"abc");
    assert_eq!(
        core::str::from_utf8(&hex_lower_32(&d256)).unwrap(),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        core::str::from_utf8(&hex_lower_64(&d512)).unwrap(),
        "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a\
         2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f"
    );

    #[cfg(feature = "alloc")]
    {
        assert_eq!(rune_sha::hex_lower(b""), "");
        assert_eq!(rune_sha::hex_lower(&[0x00, 0x0a, 0x9f, 0xff]), "000a9fff");
        assert_eq!(
            rune_sha::hex_lower(&d256),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    assert_eq!(format!("{:?}", Sha256::new()), "Sha256 { .. }");
    assert_eq!(format!("{:?}", Sha512::new()), "Sha512 { .. }");
    assert_eq!(format!("{:?}", HmacSha256::new(b"secret")), "HmacSha256 { .. }");
    assert_eq!(format!("{:?}", HmacSha512::new(b"secret")), "HmacSha512 { .. }");
}

#[test]
#[should_panic(expected = "hex output buffer too small")]
fn hex_lower_into_rejects_short_buffer() {
    let mut buf = [0u8; 5];
    hex_lower_into(&[1, 2, 3], &mut buf);
}
