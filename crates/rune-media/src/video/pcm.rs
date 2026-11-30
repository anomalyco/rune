//! Interleaved 32-bit float PCM read out of a decoder's byte buffer.

/// Decodes native-endian `f32` samples from `bytes`. The bytes need no alignment, and a
/// trailing partial sample is dropped.
pub(super) fn decode_f32_samples(bytes: &[u8]) -> Vec<f32> {
    bytes.as_chunks::<4>().0.iter().map(|b| f32::from_ne_bytes(*b)).collect()
}

#[cfg(test)]
#[path = "pcm_tests.rs"]
mod tests;
