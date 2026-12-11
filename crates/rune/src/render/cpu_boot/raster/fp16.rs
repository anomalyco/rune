//! Rounding to what an `Rgba16Float` texel keeps.

/// What an `Rgba16Float` texel keeps of `v`, rounded toward zero (as measured on Intel and
/// NVIDIA GPUs). Colours here stay far below half's largest value.
#[inline]
pub(in super::super) fn f16(v: f32) -> f32 {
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
