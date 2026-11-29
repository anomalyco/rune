//! Interleaved 32-bit float PCM read out of a decoder's byte buffer.

/// Decodes native-endian `f32` samples from `bytes`. The bytes need no alignment, and a
/// trailing partial sample is dropped.
pub(super) fn decode_f32_samples(bytes: &[u8]) -> Vec<f32> {
    bytes
        .chunks_exact(4)
        .map(|b| f32::from_ne_bytes([b[0], b[1], b[2], b[3]]))
        .collect()
}

#[cfg(test)]
#[path = "pcm_tests.rs"]
mod tests;
