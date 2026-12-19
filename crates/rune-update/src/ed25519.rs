//! Pure-Rust strict RFC 8032 Ed25519 signature verification (and optional signing).
//!
//! Uses radix-2^51 `GF(2^255 - 19)` arithmetic, complete twisted Edwards extended coordinates
//! (`add-2008-hwcd-3`, `a = -1`, `d = -121665/121666 mod p`), and `rune_sha::Sha512` (already a
//! direct dependency of `rune-update`).
//!
//! [`verify_strict`] rejects:
//! - non-canonical scalars (`S >= L`),
//! - non-canonical point encodings (`y >= 2^255 - 19` or `x == 0` with sign bit `1`),
//! - points not on Edwards25519,
//! - all 8 small-order torsion points for either `A` or `R` (`[8]P == O`), and
//! - cofactored-only equalities (checks strict `[S]B == R + [k]A`, matching RFC 8032 §5.1.7 and
//!   `ed25519-dalek::VerifyingKey::verify_strict`).
//!
//! RFC 8032 Ed25519's internal SHA-512 hash is intrinsic to this built-in verifier (and
//! [`crate::crypto::Ed25519Verifier`]) and is **not** routed through
//! [`crate::crypto::DigestProvider`]. Applications needing OS or FIPS-validated cryptography for
//! manifest signature verification must replace [`crate::crypto::SignatureVerifier`] with their
//! own OS/FIPS verifier.

#![forbid(unsafe_code)]

use rune_sha::Sha512;

const MASK51: u64 = (1u64 << 51) - 1;

/// `2 * p = 2 * (2^255 - 19)` in radix-2^51 limbs for underflow-free subtraction.
const TWO_P: [u64; 5] = [
    (MASK51 - 18) * 2,
    MASK51 * 2,
    MASK51 * 2,
    MASK51 * 2,
    MASK51 * 2,
];

/// Field prime `p = 2^255 - 19` in little-endian `u64` limbs.
const P_U64: [u64; 4] = [
    0xffff_ffff_ffff_ffed,
    0xffff_ffff_ffff_ffff,
    0xffff_ffff_ffff_ffff,
    0x7fff_ffff_ffff_ffff,
];

/// Prime-order subgroup order `L = 2^252 + 27742317777372353535851937790883648493`.
const L_U64: [u64; 4] = [
    0x5812_631a_5cf5_d3ed,
    0x14de_f9de_a2f7_9cd6,
    0x0000_0000_0000_0000,
    0x1000_0000_0000_0000,
];

/// Element of `GF(2^255 - 19)` in unsaturated 5 × 51-bit limbs (invariant: every limb `< 2^52`).
#[derive(Clone, Copy)]
struct Fe([u64; 5]);

impl Fe {
    const ZERO: Self = Self([0, 0, 0, 0, 0]);
    const ONE: Self = Self([1, 0, 0, 0, 0]);
    /// `d = -121665 / 121666 mod p`.
    const D: Self = Self([
        0x3_4dca_1359_78a3,
        0x1_a828_3b15_6ebd,
        0x5_e7a2_6001_c029,
        0x7_39c6_63a0_3cbb,
        0x5_2036_cee2_b6ff,
    ]);
    /// `2 * d mod p`.
    const TWO_D: Self = Self([
        0x6_9b94_26b2_f159,
        0x3_5050_762a_dd7a,
        0x3_cf44_c003_8052,
        0x6_738c_c740_7977,
        0x2_406d_9dc5_6dff,
    ]);
    /// Principal square root of `-1 mod p`: `2^((p - 1) / 4) mod p`.
    const SQRT_M1: Self = Self([
        0x6_1b27_4a0e_a0b0,
        0x0_d5a5_fc8f_189d,
        0x7_ef5e_9cbd_0c60,
        0x7_8595_a680_4c9e,
        0x2_b832_4804_fc1d,
    ]);

    fn reduce(mut h: [u64; 5]) -> Self {
        let c0 = h[0] >> 51;
        h[0] &= MASK51;
        h[1] += c0;
        let c1 = h[1] >> 51;
        h[1] &= MASK51;
        h[2] += c1;
        let c2 = h[2] >> 51;
        h[2] &= MASK51;
        h[3] += c2;
        let c3 = h[3] >> 51;
        h[3] &= MASK51;
        h[4] += c3;
        let c4 = h[4] >> 51;
        h[4] &= MASK51;
        h[0] += c4 * 19;
        let c0 = h[0] >> 51;
        h[0] &= MASK51;
        h[1] += c0;
        Self(h)
    }

    fn from_bytes(b: &[u8; 32]) -> Self {
        let h0 = load_le64(b, 0) & MASK51;
        let h1 = (load_le64(b, 6) >> 3) & MASK51;
        let h2 = (load_le64(b, 12) >> 6) & MASK51;
        let h3 = (load_le64(b, 19) >> 1) & MASK51;
        let h4 = (load_le64(b, 24) >> 12) & MASK51;
        Self([h0, h1, h2, h3, h4])
    }

    fn to_bytes(self) -> [u8; 32] {
        let mut h = Self::reduce(Self::reduce(self.0).0).0;
        // Compute q = 1 iff h >= p = 2^255 - 19, else 0.
        let mut q = (h[0] + 19) >> 51;
        q = (h[1] + q) >> 51;
        q = (h[2] + q) >> 51;
        q = (h[3] + q) >> 51;
        q = (h[4] + q) >> 51;
        h[0] += 19 * q;
        let c0 = h[0] >> 51;
        h[0] &= MASK51;
        h[1] += c0;
        let c1 = h[1] >> 51;
        h[1] &= MASK51;
        h[2] += c1;
        let c2 = h[2] >> 51;
        h[2] &= MASK51;
        h[3] += c2;
        let c3 = h[3] >> 51;
        h[3] &= MASK51;
        h[4] += c3;
        h[4] &= MASK51;

        let s0 = h[0] | (h[1] << 51);
        let s1 = (h[1] >> 13) | (h[2] << 38);
        let s2 = (h[2] >> 26) | (h[3] << 25);
        let s3 = (h[3] >> 39) | (h[4] << 12);
        u64x4_to_bytes([s0, s1, s2, s3])
    }

    fn add(self, rhs: Self) -> Self {
        Self::reduce([
            self.0[0] + rhs.0[0],
            self.0[1] + rhs.0[1],
            self.0[2] + rhs.0[2],
            self.0[3] + rhs.0[3],
            self.0[4] + rhs.0[4],
        ])
    }

    fn sub(self, rhs: Self) -> Self {
        Self::reduce([
            self.0[0] + TWO_P[0] - rhs.0[0],
            self.0[1] + TWO_P[1] - rhs.0[1],
            self.0[2] + TWO_P[2] - rhs.0[2],
            self.0[3] + TWO_P[3] - rhs.0[3],
            self.0[4] + TWO_P[4] - rhs.0[4],
        ])
    }

    fn negate(self) -> Self {
        Self::ZERO.sub(self)
    }

    fn mul(self, rhs: Self) -> Self {
        let [a0, a1, a2, a3, a4] = self.0.map(u128::from);
        let [b0, b1, b2, b3, b4] = rhs.0.map(u128::from);
        let b1_19 = b1 * 19;
        let b2_19 = b2 * 19;
        let b3_19 = b3 * 19;
        let b4_19 = b4 * 19;

        let mut t0 = a0 * b0 + a1 * b4_19 + a2 * b3_19 + a3 * b2_19 + a4 * b1_19;
        let mut t1 = a0 * b1 + a1 * b0 + a2 * b4_19 + a3 * b3_19 + a4 * b2_19;
        let mut t2 = a0 * b2 + a1 * b1 + a2 * b0 + a3 * b4_19 + a4 * b3_19;
        let mut t3 = a0 * b3 + a1 * b2 + a2 * b1 + a3 * b0 + a4 * b4_19;
        let mut t4 = a0 * b4 + a1 * b3 + a2 * b2 + a3 * b1 + a4 * b0;

        let mask = u128::from(MASK51);
        t1 += t0 >> 51;
        t0 &= mask;
        t2 += t1 >> 51;
        t1 &= mask;
        t3 += t2 >> 51;
        t2 &= mask;
        t4 += t3 >> 51;
        t3 &= mask;
        t0 += (t4 >> 51) * 19;
        t4 &= mask;
        t1 += t0 >> 51;
        t0 &= mask;

        Self([t0 as u64, t1 as u64, t2 as u64, t3 as u64, t4 as u64])
    }

    fn square(self) -> Self {
        self.mul(self)
    }

    fn pow2k(mut self, k: u32) -> Self {
        for _ in 0..k {
            self = self.square();
        }
        self
    }

    /// Returns `(self^(2^250 - 1), self^11)`.
    fn pow22501(self) -> (Self, Self) {
        let t0 = self.square();
        let t1 = t0.pow2k(2);
        let t2 = self.mul(t1);
        let t3 = t0.mul(t2);
        let t5 = t2.mul(t3.square());
        let t6 = t5.pow2k(5).mul(t5);
        let t7 = t6.pow2k(10).mul(t6);
        let t8 = t7.pow2k(20).mul(t7);
        let t9 = t8.pow2k(10).mul(t6);
        let t10 = t9.pow2k(50).mul(t9);
        let t11 = t10.pow2k(100).mul(t10);
        let t12 = t11.pow2k(50).mul(t9);
        (t12, t3)
    }

    /// Computes `self^(p - 2) = self^(2^255 - 21)` (modular inverse for nonzero elements).
    fn invert(self) -> Self {
        let (t12, t3) = self.pow22501();
        t12.pow2k(5).mul(t3)
    }

    /// Computes `self^((p - 5) / 8) = self^(2^252 - 3)`.
    fn pow_p58(self) -> Self {
        let (t12, _) = self.pow22501();
        t12.pow2k(2).mul(self)
    }

    fn ct_select(a: Self, b: Self, mask: u64) -> Self {
        Self([
            (a.0[0] & !mask) | (b.0[0] & mask),
            (a.0[1] & !mask) | (b.0[1] & mask),
            (a.0[2] & !mask) | (b.0[2] & mask),
            (a.0[3] & !mask) | (b.0[3] & mask),
            (a.0[4] & !mask) | (b.0[4] & mask),
        ])
    }
}

/// Extended twisted Edwards point `(X : Y : Z : T)` with `x = X/Z`, `y = Y/Z`, `x*y = T/Z`.
#[derive(Clone, Copy)]
struct Point {
    x: Fe,
    y: Fe,
    z: Fe,
    t: Fe,
}

impl Point {
    const IDENTITY: Self = Self {
        x: Fe::ZERO,
        y: Fe::ONE,
        z: Fe::ONE,
        t: Fe::ZERO,
    };

    /// RFC 8032 §5.1 base point `B` (`y = 4/5 mod p`, even `x`).
    const BASE: Self = Self {
        x: Fe([
            0x6_2d60_8f25_d51a,
            0x4_12a4_b4f6_592a,
            0x7_5b71_71a4_b31d,
            0x1_ff60_5271_18fe,
            0x2_1693_6d3c_d6e5,
        ]),
        y: Fe([
            0x6_6666_6666_6658,
            0x4_cccc_cccc_cccc,
            0x1_9999_9999_9999,
            0x3_3333_3333_3333,
            0x6_6666_6666_6666,
        ]),
        z: Fe::ONE,
        t: Fe([
            0x6_8ab3_a5b7_dda3,
            0x0_0eea_2a5e_adbb,
            0x2_af8d_f483_c27e,
            0x3_32b3_7527_4732,
            0x6_7875_f0fd_78b7,
        ]),
    };

    /// Complete unified addition (`add-2008-hwcd-3`), valid for all pairs including doubling.
    fn add(&self, rhs: &Self) -> Self {
        let a = self.y.sub(self.x).mul(rhs.y.sub(rhs.x));
        let b = self.y.add(self.x).mul(rhs.y.add(rhs.x));
        let c = self.t.mul(Fe::TWO_D).mul(rhs.t);
        let z1z2 = self.z.mul(rhs.z);
        let d = z1z2.add(z1z2);
        let e = b.sub(a);
        let f = d.sub(c);
        let g = d.add(c);
        let h = b.add(a);
        Self {
            x: e.mul(f),
            y: g.mul(h),
            z: f.mul(g),
            t: e.mul(h),
        }
    }

    fn negate(&self) -> Self {
        Self {
            x: self.x.negate(),
            y: self.y,
            z: self.z,
            t: self.t.negate(),
        }
    }

    fn ct_select(a: &Self, b: &Self, mask: u64) -> Self {
        Self {
            x: Fe::ct_select(a.x, b.x, mask),
            y: Fe::ct_select(a.y, b.y, mask),
            z: Fe::ct_select(a.z, b.z, mask),
            t: Fe::ct_select(a.t, b.t, mask),
        }
    }

    /// Constant-time 256-bit scalar multiplication `[scalar_le]self`.
    fn scalar_mul(&self, scalar_le: &[u8; 32]) -> Self {
        let mut acc = Self::IDENTITY;
        let mut addend = *self;
        for &byte in scalar_le {
            for bit in 0..8 {
                let mask = 0u64.wrapping_sub(u64::from((byte >> bit) & 1));
                let sum = acc.add(&addend);
                acc = Self::ct_select(&acc, &sum, mask);
                addend = addend.add(&addend);
            }
        }
        acc
    }

    fn compress(&self) -> [u8; 32] {
        let z_inv = self.z.invert();
        let x = self.x.mul(z_inv).to_bytes();
        let mut y = self.y.mul(z_inv).to_bytes();
        y[31] |= (x[0] & 1) << 7;
        y
    }

    /// Strict RFC 8032 §5.1.3 decompression rejecting `y >= p`, non-canonical `-0`, and
    /// off-curve coordinates.
    fn decompress_strict(bytes: &[u8; 32]) -> Option<Self> {
        let mut y_limbs = bytes_to_u64x4(bytes);
        y_limbs[3] &= 0x7fff_ffff_ffff_ffff;
        if !sub_with_borrow(y_limbs, P_U64).1 {
            return None;
        }
        let sign = bytes[31] >> 7;
        let y = Fe::from_bytes(bytes);
        let y2 = y.square();
        let u = y2.sub(Fe::ONE);
        let v = y2.mul(Fe::D).add(Fe::ONE);
        let v3 = v.square().mul(v);
        let v7 = v3.square().mul(v);
        let mut x = u.mul(v3).mul(u.mul(v7).pow_p58());

        let vx2 = v.mul(x.square()).to_bytes();
        if !ct_eq_32(&vx2, &u.to_bytes()) {
            if ct_eq_32(&vx2, &u.negate().to_bytes()) {
                x = x.mul(Fe::SQRT_M1);
            } else {
                return None;
            }
        }
        let x_bytes = x.to_bytes();
        if ct_eq_32(&x_bytes, &[0u8; 32]) && sign == 1 {
            return None;
        }
        if (x_bytes[0] & 1) != sign {
            x = x.negate();
        }
        Some(Self {
            x,
            y,
            z: Fe::ONE,
            t: x.mul(y),
        })
    }

    /// Returns `true` iff `[8]self == O` (the 8-element torsion subgroup of Edwards25519).
    fn is_small_order(&self) -> bool {
        let p2 = self.add(self);
        let p4 = p2.add(&p2);
        let p8 = p4.add(&p4);
        ct_eq_32(&p8.x.to_bytes(), &[0u8; 32]) && ct_eq_32(&p8.y.to_bytes(), &p8.z.to_bytes())
    }
}

fn load_le64(b: &[u8; 32], offset: usize) -> u64 {
    let mut chunk = [0u8; 8];
    chunk.copy_from_slice(&b[offset..offset + 8]);
    u64::from_le_bytes(chunk)
}

fn bytes_to_u64x4(b: &[u8; 32]) -> [u64; 4] {
    [
        load_le64(b, 0),
        load_le64(b, 8),
        load_le64(b, 16),
        load_le64(b, 24),
    ]
}

fn u64x4_to_bytes(limbs: [u64; 4]) -> [u8; 32] {
    let mut out = [0u8; 32];
    for (i, limb) in limbs.iter().enumerate() {
        out[i * 8..i * 8 + 8].copy_from_slice(&limb.to_le_bytes());
    }
    out
}

fn sub_with_borrow(a: [u64; 4], b: [u64; 4]) -> ([u64; 4], bool) {
    let (d0, b0) = a[0].overflowing_sub(b[0]);
    let (t1, b1a) = a[1].overflowing_sub(b[1]);
    let (d1, b1b) = t1.overflowing_sub(u64::from(b0));
    let (t2, b2a) = a[2].overflowing_sub(b[2]);
    let (d2, b2b) = t2.overflowing_sub(u64::from(b1a | b1b));
    let (t3, b3a) = a[3].overflowing_sub(b[3]);
    let (d3, b3b) = t3.overflowing_sub(u64::from(b2a | b2b));
    ([d0, d1, d2, d3], b3a | b3b)
}

fn ct_sub_l_if_ge(a: [u64; 4]) -> [u64; 4] {
    let (diff, borrow) = sub_with_borrow(a, L_U64);
    let keep_diff = 0u64.wrapping_sub(u64::from(!borrow));
    [
        (a[0] & !keep_diff) | (diff[0] & keep_diff),
        (a[1] & !keep_diff) | (diff[1] & keep_diff),
        (a[2] & !keep_diff) | (diff[2] & keep_diff),
        (a[3] & !keep_diff) | (diff[3] & keep_diff),
    ]
}

/// Constant-time reduction of a 512-bit little-endian integer modulo `L`.
fn reduce_512_mod_l(bytes: &[u8; 64]) -> [u8; 32] {
    let mut acc = [0u64; 4];
    for &byte in bytes.iter().rev() {
        for bit in (0..8).rev() {
            let b = u64::from((byte >> bit) & 1);
            // `acc < L < 2^253`, so doubling + 1 stays `< 2^254 < 2^256`.
            let c0 = acc[0] >> 63;
            let c1 = acc[1] >> 63;
            let c2 = acc[2] >> 63;
            acc[0] = (acc[0] << 1) | b;
            acc[1] = (acc[1] << 1) | c0;
            acc[2] = (acc[2] << 1) | c1;
            acc[3] = (acc[3] << 1) | c2;
            acc = ct_sub_l_if_ge(acc);
        }
    }
    u64x4_to_bytes(acc)
}

fn ct_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(feature = "ed25519-sign")]
fn scalar_mul_add_mod_l(r: &[u8; 32], k: &[u8; 32], a: &[u8; 32]) -> [u8; 32] {
    use crate::zeroize::Zeroizing;

    let r_limbs = Zeroizing::new(bytes_to_u64x4(r));
    let k_limbs = bytes_to_u64x4(k);
    let a_limbs = Zeroizing::new(bytes_to_u64x4(a));
    let mut wide = Zeroizing::new([0u64; 8]);
    wide[..4].copy_from_slice(&*r_limbs);
    for (i, &ki) in k_limbs.iter().enumerate() {
        let mut carry = 0u128;
        for (j, &aj) in a_limbs.iter().enumerate() {
            let prod = u128::from(ki) * u128::from(aj) + u128::from(wide[i + j]) + carry;
            wide[i + j] = prod as u64;
            carry = prod >> 64;
        }
        wide[i + 4] = (u128::from(wide[i + 4]) + carry) as u64;
    }
    let mut wide_bytes = Zeroizing::new([0u8; 64]);
    for (i, limb) in wide.iter().enumerate() {
        wide_bytes[i * 8..i * 8 + 8].copy_from_slice(&limb.to_le_bytes());
    }
    reduce_512_mod_l(&wide_bytes)
}

/// Strictly verifies a 64-byte Ed25519 signature over `message` against `public_key`.
///
/// The internal SHA-512 challenge hash (`H(R || A || M)`) is intrinsic to RFC 8032 Ed25519 and is
/// not delegated to [`crate::crypto::DigestProvider`]; callers requiring OS/FIPS manifest signing
/// must supply a custom [`crate::crypto::SignatureVerifier`].
pub(crate) fn verify_strict(public_key: &[u8; 32], message: &[u8], signature: &[u8; 64]) -> bool {
    let mut r_bytes = [0u8; 32];
    let mut s_bytes = [0u8; 32];
    r_bytes.copy_from_slice(&signature[..32]);
    s_bytes.copy_from_slice(&signature[32..]);

    if !sub_with_borrow(bytes_to_u64x4(&s_bytes), L_U64).1 {
        return false;
    }
    let Some(a_point) = Point::decompress_strict(public_key) else {
        return false;
    };
    let Some(r_point) = Point::decompress_strict(&r_bytes) else {
        return false;
    };
    if a_point.is_small_order() || r_point.is_small_order() {
        return false;
    }

    let mut hasher = Sha512::new();
    hasher.update(r_bytes);
    hasher.update(public_key);
    hasher.update(message);
    let k_hash: [u8; 64] = hasher.finalize();
    let k_bytes = reduce_512_mod_l(&k_hash);

    let expected_r = Point::BASE
        .scalar_mul(&s_bytes)
        .add(&a_point.negate().scalar_mul(&k_bytes))
        .compress();
    ct_eq_32(&expected_r, &r_bytes)
}

/// Derives the 32-byte Ed25519 public verifying key from a 32-byte RFC 8032 secret seed.
#[cfg(feature = "ed25519-sign")]
pub(crate) fn public_key_from_secret(secret_key: &[u8; 32]) -> [u8; 32] {
    use crate::zeroize::Zeroizing;

    let h = Zeroizing::new(Sha512::digest(secret_key));
    let mut a = Zeroizing::new([0u8; 32]);
    a.copy_from_slice(&h[..32]);
    a[0] &= 248;
    a[31] &= 63;
    a[31] |= 64;
    Point::BASE.scalar_mul(&a).compress()
}

/// Produces a deterministic 64-byte RFC 8032 Ed25519 signature over `message`.
#[cfg(feature = "ed25519-sign")]
pub(crate) fn sign_message(secret_key: &[u8; 32], message: &[u8]) -> [u8; 64] {
    use crate::zeroize::Zeroizing;

    let h = Zeroizing::new(Sha512::digest(secret_key));
    let mut a = Zeroizing::new([0u8; 32]);
    a.copy_from_slice(&h[..32]);
    a[0] &= 248;
    a[31] &= 63;
    a[31] |= 64;
    let public_key = Point::BASE.scalar_mul(&a).compress();

    let mut r_hasher = Sha512::new();
    r_hasher.update(&h[32..64]);
    r_hasher.update(message);
    let r_digest = Zeroizing::new(r_hasher.finalize());
    let r = Zeroizing::new(reduce_512_mod_l(&r_digest));
    let r_enc = Point::BASE.scalar_mul(&r).compress();

    let mut k_hasher = Sha512::new();
    k_hasher.update(r_enc);
    k_hasher.update(public_key);
    k_hasher.update(message);
    let k_digest: [u8; 64] = k_hasher.finalize();
    let k = reduce_512_mod_l(&k_digest);

    let s = scalar_mul_add_mod_l(&r, &k, &a);
    let mut sig = [0u8; 64];
    sig[..32].copy_from_slice(&r_enc);
    sig[32..].copy_from_slice(&s);
    sig
}

#[cfg(test)]
#[path = "ed25519_tests.rs"]
mod tests;
