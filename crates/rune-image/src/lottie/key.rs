//! Cache-key hashing and immediate-error helpers for [`LottieCache`](super::LottieCache).

use std::sync::Arc;

use rune_vector::{DotLottieLimits, LottieError};

use crate::ImageLimits;
use crate::decode::hash_limits;

use super::handle::{Lottie, LottieId, State};

#[cold]
#[inline(never)]
pub(super) fn immediate_error(
    id: LottieId,
    source_url: Option<Arc<str>>,
    animation_id: Option<&str>,
    err: LottieError,
) -> Lottie {
    let state = Arc::new(State::new(
        id,
        source_url,
        animation_id.map(Arc::from),
    ));
    state.set_immediate_error(err);
    Lottie::new(state)
}

pub(super) fn url_cache_id(
    url: &str,
    animation_id: Option<&str>,
    limits: &DotLottieLimits,
    image_limits: ImageLimits,
) -> LottieId {
    let mut hash = rune_core::blake3::Hasher::new();
    hash.update(b"rune-lottie-url\0");
    hash.update(url.as_bytes());
    hash_opt_str(&mut hash, animation_id);
    hash_dotlottie_limits(&mut hash, limits);
    hash_limits(&mut hash, image_limits);
    *hash.finalize().as_bytes()
}

pub(super) fn hash_opt_str(hash: &mut rune_core::blake3::Hasher, value: Option<&str>) {
    match value {
        None => {
            hash.update(&[0]);
        }
        Some(s) => {
            hash.update(&[1]);
            hash.update(&(s.len() as u64).to_le_bytes());
            hash.update(s.as_bytes());
        }
    }
}

pub(super) fn hash_dotlottie_limits(hash: &mut rune_core::blake3::Hasher, limits: &DotLottieLimits) {
    let l = &limits.lottie;
    hash.update(&(l.max_bytes as u64).to_le_bytes());
    hash.update(&(l.max_json_depth as u64).to_le_bytes());
    hash.update(&(l.max_json_values as u64).to_le_bytes());
    hash.update(&l.max_dimension.to_bits().to_le_bytes());
    hash.update(&(l.max_layers as u64).to_le_bytes());
    hash.update(&(l.max_shapes as u64).to_le_bytes());
    hash.update(&(l.max_keyframes as u64).to_le_bytes());
    hash.update(&(l.max_total_keyframes as u64).to_le_bytes());
    hash.update(&(l.max_vertices as u64).to_le_bytes());
    hash.update(&(l.max_total_vertices as u64).to_le_bytes());
    hash.update(&(l.max_precomp_depth as u64).to_le_bytes());
    hash.update(&(l.max_repeater_copies as u64).to_le_bytes());
    hash.update(&(l.max_markers as u64).to_le_bytes());
    hash.update(&(limits.max_archive_bytes as u64).to_le_bytes());
    hash.update(&(limits.max_entries as u64).to_le_bytes());
    hash.update(&(limits.max_entry_bytes as u64).to_le_bytes());
    hash.update(&(limits.max_total_decompressed_bytes as u64).to_le_bytes());
    hash.update(&(limits.max_compression_ratio as u64).to_le_bytes());
    hash.update(&(limits.max_manifest_bytes as u64).to_le_bytes());
    hash.update(&(limits.max_image_assets as u64).to_le_bytes());
    hash.update(&(limits.max_image_bytes as u64).to_le_bytes());
}
