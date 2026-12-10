//! Freshness check for the committed `math` WebAssembly module and KaTeX font pack when
//! `feature = "math"` is enabled (zero build-dependencies).

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

fn sha256_hex(data: &[u8]) -> String {
    #[rustfmt::skip]
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] =
        [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity((data.len() + 9).div_ceil(64) * 64);
    msg.extend_from_slice(data);
    msg.push(0x80);
    // Zero-pad to 56 mod 64, leaving room for the 8-byte length.
    msg.resize((msg.len() + 8).next_multiple_of(64) - 8, 0);
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([chunk[4 * i], chunk[4 * i + 1], chunk[4 * i + 2], chunk[4 * i + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            (hh, g, f, e, d, c, b, a) = (g, f, e, d.wrapping_add(t1), c, b, a, t1.wrapping_add(t2));
        }
        for (slot, delta) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(delta);
        }
    }
    let mut out = String::with_capacity(64);
    for b in h.iter().flat_map(|word| word.to_be_bytes()) {
        write!(out, "{b:02x}").ok();
    }
    out
}

fn extract_const<'a>(src: &'a str, name: &str) -> &'a str {
    let needle = format!("const {name}: &str = \"");
    let start = src.find(&needle).unwrap_or_else(|| panic!("missing {name} in src/math/wasm_hash.rs")) + needle.len();
    let rest = &src[start..];
    &rest[..rest.find('"').unwrap_or_else(|| panic!("unterminated {name} in src/math/wasm_hash.rs"))]
}

fn read(path: &Path) -> Vec<u8> {
    std::fs::read(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

fn main() {
    println!("cargo:rerun-if-env-changed=CARGO_FEATURE_MATH");
    if std::env::var_os("CARGO_FEATURE_MATH").is_none() {
        return;
    }
    let root = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap_or_default());
    let hash_path = root.join("src/math/wasm_hash.rs");
    let assets = ["assets/math/ratex-math.wasm.deflate", "assets/math/katex-fonts.pack.deflate"];
    println!("cargo:rerun-if-changed={}", hash_path.display());
    for rel in assets {
        println!("cargo:rerun-if-changed={}", root.join(rel).display());
    }

    let hash_src = std::fs::read_to_string(&hash_path).unwrap_or_else(|e| panic!("read {}: {e}", hash_path.display()));
    let want_guest = extract_const(&hash_src, "GUEST_SOURCE_SHA256");
    let wants = ["WASM_DEFLATE_SHA256", "KATEX_FONTS_SHA256"].map(|name| extract_const(&hash_src, name));
    for (rel, want) in assets.into_iter().zip(wants) {
        let got = sha256_hex(&read(&root.join(rel)));
        assert_eq!(got, want, "{rel} is out of sync with src/math/wasm_hash.rs; run scripts/build-math-wasm.sh");
    }

    // In a workspace checkout, also ensure `tools/ratex-math-wasm/` sources match `wasm_hash.rs`.
    let guest_dir = root.join("../../tools/ratex-math-wasm");
    if guest_dir.join("Cargo.toml").exists() {
        let mut buf = Vec::new();
        for rel in ["rust-toolchain.toml", "Cargo.toml", "Cargo.lock", "src/lib.rs"] {
            let p = guest_dir.join(rel);
            println!("cargo:rerun-if-changed={}", p.display());
            let raw = read(&p);
            buf.extend_from_slice(rel.as_bytes());
            buf.push(0);
            buf.extend(raw.iter().filter(|&&b| b != b'\r'));
            buf.push(0);
        }
        let got_guest = sha256_hex(&buf);
        assert_eq!(
            got_guest, want_guest,
            "tools/ratex-math-wasm/ changed without regenerating assets/math/ratex-math.wasm.deflate; run scripts/build-math-wasm.sh"
        );
    }
}
