//! Rounding to what an `Rgba16Float` texel keeps.

/// Largest finite magnitude representable in IEEE-754 binary16 (`(2 - 2^-10) × 2^15`).
pub(in super::super) const F16_MAX: f32 = 65504.0;

/// What an `Rgba16Float` texel keeps of `v`, rounded toward zero (as measured on Intel and
/// NVIDIA GPUs). Finite magnitudes above [`F16_MAX`] saturate to `±F16_MAX`, matching F16C RTZ
/// and [`f32_to_f16_bits_rtz`].
#[inline]
pub(in super::super) fn f16(v: f32) -> f32 {
    if v.is_finite() && v.abs() > F16_MAX {
        return F16_MAX.copysign(v);
    }
    if v.abs() >= 6.103_515_6e-5 {
        // 10 of f32's 23 mantissa bits stay (truncated toward zero).
        return f32::from_bits(v.to_bits() & 0xffff_e000);
    }
    // Subnormal halves are whole multiples of 2^-24.
    const M: f32 = 16_777_216.0;
    (v * M).trunc() / M
}

#[cfg(all(target_arch = "x86_64", not(target_os = "android")))]
#[inline(always)]
fn has_f16c() -> bool {
    if cfg!(target_feature = "f16c") {
        return true;
    }
    static F16C: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
    let v = F16C.load(std::sync::atomic::Ordering::Relaxed);
    if v != 0 {
        return v == 2;
    }
    detect_f16c(&F16C)
}

#[cfg(all(target_arch = "x86_64", not(target_os = "android")))]
#[cold]
#[inline(never)]
fn detect_f16c(slot: &std::sync::atomic::AtomicU8) -> bool {
    let on = std::arch::is_x86_feature_detected!("f16c");
    slot.store(if on { 2 } else { 1 }, std::sync::atomic::Ordering::Relaxed);
    on
}

/// Packs one `f32` into IEEE-754 binary16 bits rounded toward zero, 0-ULP bit-identical to
/// [`f16`] for every finite colour in binary16 range (`|v| <= 65504.0`).
#[inline]
pub(in super::super) fn f32_to_f16_bits_rtz(v: f32) -> u16 {
    let bits = v.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32;
    let mant = bits & 0x007f_ffff;
    if exp == 0xff {
        return if mant == 0 {
            sign | 0x7c00
        } else {
            sign | 0x7e00 | ((mant >> 13) as u16)
        };
    }
    let e = exp - 127;
    if e > 15 {
        return sign | 0x7bff;
    }
    if e >= -14 {
        return sign | (((e + 15) as u16) << 10) | ((mant >> 13) as u16);
    }
    if e >= -24 {
        let shift = (126 - exp) as u32;
        return sign | (((0x0080_0000 | mant) >> shift) as u16);
    }
    sign
}

/// Packs four `f32` channels into IEEE-754 binary16 bits rounded toward zero (`8 B/texel`).
#[inline]
#[allow(unsafe_code)]
pub(in super::super) fn f32x4_to_f16_bits(v: [f32; 4]) -> [u16; 4] {
    #[cfg(all(target_arch = "x86_64", not(target_os = "android")))]
    if has_f16c() {
        // SAFETY: the CPU has F16C (checked).
        return unsafe { f32x4_to_f16_bits_f16c(v) };
    }
    v.map(f32_to_f16_bits_rtz)
}

/// Unpacks four IEEE-754 binary16 channels back to `[f32; 4]`.
#[inline]
#[allow(unsafe_code)]
pub(in super::super) fn f16_bits_to_f32x4(h: [u16; 4]) -> [f32; 4] {
    #[cfg(all(target_arch = "x86_64", not(target_os = "android")))]
    if has_f16c() {
        // SAFETY: the CPU has F16C (checked).
        return unsafe { f16_bits_to_f32x4_f16c(h) };
    }
    h.map(crate::render::f16_bits_to_f32)
}

/// `f16` on four values at once: F16C's conversion where the CPU has it.
/// Disabled on Android `x86_64`, where emulators (`-qemu -cpu qemu64`) falsely advertise
/// `F16C` via CPUID and trap with `SIGILL` on `vcvtps2ph` / `vcvtph2ps` (Ref #4059).
#[inline]
#[allow(unsafe_code)]
pub(in super::super) fn f16x4(v: [f32; 4]) -> [f32; 4] {
    #[cfg(all(target_arch = "x86_64", not(target_os = "android")))]
    if has_f16c() {
        // SAFETY: the CPU has F16C (checked).
        return unsafe { f16x4_f16c(v) };
    }
    v.map(f16)
}

#[cfg(all(target_arch = "x86_64", not(target_os = "android")))]
#[target_feature(enable = "f16c")]
#[allow(unsafe_code)]
unsafe fn f32x4_to_f16_bits_f16c(v: [f32; 4]) -> [u16; 4] {
    use std::arch::x86_64::*;
    // SAFETY: `v` holds four floats; CPU has F16C.
    let bits = unsafe {
        let x = _mm_loadu_ps(v.as_ptr());
        let h = _mm_cvtps_ph::<_MM_FROUND_TO_ZERO>(x);
        _mm_cvtsi128_si64(h) as u64
    };
    [bits as u16, (bits >> 16) as u16, (bits >> 32) as u16, (bits >> 48) as u16]
}

#[cfg(all(target_arch = "x86_64", not(target_os = "android")))]
#[target_feature(enable = "f16c")]
#[allow(unsafe_code)]
unsafe fn f16_bits_to_f32x4_f16c(h: [u16; 4]) -> [f32; 4] {
    use std::arch::x86_64::*;
    let bits = u64::from(h[0])
        | (u64::from(h[1]) << 16)
        | (u64::from(h[2]) << 32)
        | (u64::from(h[3]) << 48);
    let mut out = [0.0f32; 4];
    // SAFETY: `out` holds four floats; CPU has F16C.
    unsafe {
        let x = _mm_cvtph_ps(_mm_cvtsi64_si128(bits as i64));
        _mm_storeu_ps(out.as_mut_ptr(), x);
    }
    out
}

#[cfg(all(target_arch = "x86_64", not(target_os = "android")))]
#[target_feature(enable = "f16c")]
#[allow(unsafe_code)]
unsafe fn f16x4_f16c(v: [f32; 4]) -> [f32; 4] {
    use std::arch::x86_64::*;
    let mut out = [0.0f32; 4];
    // SAFETY: both arrays hold four floats.
    unsafe {
        let x = _mm_loadu_ps(v.as_ptr());
        let h = _mm_cvtps_ph::<_MM_FROUND_TO_ZERO>(x);
        _mm_storeu_ps(out.as_mut_ptr(), _mm_cvtph_ps(h));
    }
    out
}
