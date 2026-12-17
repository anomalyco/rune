//! Pure-Rust render-GPU video decoder scoring for hybrid Linux machines.
//!
//! Keeps GStreamer's default factory ranks untouched on unknown or software GPUs, and aligns
//! hardware decoder preference (`nv*dec`, `varenderD<minor>*`, `va*dec`) with Rune's active
//! Vulkan render GPU so decoded dmabufs land on the same GPU that samples them.

use std::ffi::{c_int, c_uint};

#[cfg(target_os = "linux")]
pub(super) use crate::native_surface::linux::RenderGpuInfo;

/// Cross-platform mirror of `native_surface::linux::RenderGpuInfo` so decoder scoring tests run on
/// every host OS.
#[cfg(not(target_os = "linux"))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RenderGpuInfo {
    pub vendor_id: u32,
    pub render_node: Option<String>,
}

/// PCI vendor ID for NVIDIA GPUs.
pub(super) const PCI_VENDOR_NVIDIA: u32 = 0x10de;
/// PCI vendor ID for Intel GPUs.
pub(super) const PCI_VENDOR_INTEL: u32 = 0x8086;
/// PCI vendor ID for AMD GPUs.
pub(super) const PCI_VENDOR_AMD: u32 = 0x1002;

/// Target `GstRank` for the primary hardware decoder family matching Rune's active render GPU
/// (`GST_RANK_PRIMARY + 64`, above default `GST_RANK_PRIMARY + 1` and software decoders).
pub(super) const RANK_PREFERRED_PRIMARY: i32 = 320;
/// Target `GstRank` for secondary matching decoders (such as `nvidia-vaapi-driver` on NVIDIA or
/// legacy `vaapi*` on Intel/AMD), still above software decoders (`256`).
pub(super) const RANK_PREFERRED_SECONDARY: i32 = 288;
/// Target `GstRank` for hardware decoders belonging to a different GPU than Rune's render GPU
/// (`GST_RANK_MARGINAL`, below matching hardware and software decoders while remaining usable as
/// a last resort).
pub(super) const RANK_DEMOTED: i32 = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VaDecoder<'a> {
    /// Explicit render-node VA decoder (`varenderD129h264dec` -> `"renderD129"`).
    RenderNode(&'a str),
    /// Default-node VA or legacy VA-API decoder (`vah264dec`, `vaapih264dec`, typically
    /// `/dev/dri/renderD128`).
    DefaultNode { legacy_vaapi: bool },
}

fn is_nvidia_decoder(name: &str) -> bool {
    if name == "nvdec" || name == "nvv4l2decoder" {
        return true;
    }
    if name.starts_with("nvv4l2") && name.ends_with("dec") {
        return true;
    }
    name.starts_with("nv") && (name.ends_with("dec") || name.ends_with("decoder"))
}

fn parse_va_decoder(name: &str) -> Option<VaDecoder<'_>> {
    if let Some(rest) = name.strip_prefix("varenderD") {
        let digits_len = rest.bytes().take_while(u8::is_ascii_digit).count();
        if digits_len == 0 {
            return None;
        }
        let codec = &rest[digits_len..];
        if codec.ends_with("dec") || codec.ends_with("decoder") {
            let tag = &name[2..2 + "renderD".len() + digits_len];
            return Some(VaDecoder::RenderNode(tag));
        }
        return None;
    }
    if name.starts_with("vaapi")
        && (name.ends_with("dec") || name.ends_with("decode") || name.ends_with("decodebin"))
    {
        return Some(VaDecoder::DefaultNode { legacy_vaapi: true });
    }
    if let Some(rest) = name.strip_prefix("va")
        && !rest.is_empty()
        && (rest.ends_with("dec") || rest.ends_with("decoder"))
    {
        return Some(VaDecoder::DefaultNode { legacy_vaapi: false });
    }
    None
}

fn normalize_render_node_tag(render_node: Option<&str>) -> Option<&str> {
    let raw = render_node?.trim();
    let tag = raw.strip_prefix("/dev/dri/").unwrap_or(raw);
    let digits = tag.strip_prefix("renderD")?;
    (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())).then_some(tag)
}

/// Computes the desired `GstRank` override for GStreamer element factory `factory_name` given
/// Rune's active Vulkan render GPU.
///
/// Returns `None` when the factory should keep GStreamer's default rank (all non-hardware
/// factories, software decoders, and any factory when `gpu` is `None` or an unknown/software GPU).
pub(super) fn score_decoder_factory(
    factory_name: &str,
    gpu: Option<&RenderGpuInfo>,
) -> Option<i32> {
    let gpu = gpu?;
    let gpu_node = normalize_render_node_tag(gpu.render_node.as_deref());

    match gpu.vendor_id {
        PCI_VENDOR_NVIDIA => {
            if is_nvidia_decoder(factory_name) {
                return Some(RANK_PREFERRED_PRIMARY);
            }
            match parse_va_decoder(factory_name)? {
                VaDecoder::RenderNode(node) => {
                    if gpu_node == Some(node) {
                        Some(RANK_PREFERRED_SECONDARY)
                    } else {
                        Some(RANK_DEMOTED)
                    }
                }
                VaDecoder::DefaultNode { .. } => {
                    if gpu_node == Some("renderD128") {
                        Some(RANK_PREFERRED_SECONDARY)
                    } else {
                        Some(RANK_DEMOTED)
                    }
                }
            }
        }
        PCI_VENDOR_INTEL | PCI_VENDOR_AMD => {
            if is_nvidia_decoder(factory_name) {
                return Some(RANK_DEMOTED);
            }
            match parse_va_decoder(factory_name)? {
                VaDecoder::RenderNode(node) => {
                    if gpu_node == Some(node) {
                        Some(RANK_PREFERRED_PRIMARY)
                    } else {
                        Some(RANK_DEMOTED)
                    }
                }
                VaDecoder::DefaultNode { legacy_vaapi } => {
                    if gpu_node.is_none() || gpu_node == Some("renderD128") {
                        Some(if legacy_vaapi {
                            RANK_PREFERRED_SECONDARY
                        } else {
                            RANK_PREFERRED_PRIMARY
                        })
                    } else {
                        Some(RANK_DEMOTED)
                    }
                }
            }
        }
        _ => None,
    }
}

/// Neutral sort score assigned to factories not overridden by [`score_decoder_factory`] (such as
/// software decoders `avdec_h264` / `dav1ddec`, matching `GST_RANK_PRIMARY = 256`), placing them
/// strictly between matching-GPU hardware decoders and demoted mismatched-GPU hardware decoders.
pub(super) const RANK_NEUTRAL: i32 = 256;

/// Whether `gpu` is a recognized NVIDIA, Intel, or AMD render GPU that benefits from per-pipeline
/// `autoplug-sort` decoder ordering.
pub(super) fn prefers_custom_decoder_order(gpu: Option<&RenderGpuInfo>) -> bool {
    matches!(
        gpu.map(|g| g.vendor_id),
        Some(PCI_VENDOR_NVIDIA | PCI_VENDOR_INTEL | PCI_VENDOR_AMD)
    )
}

/// Whether Linux pipeline construction should prefer `playbin` over `playbin3`.
///
/// `playbin` exposes `uridecodebin`/`decodebin`'s per-pipeline `autoplug-sort` (render-GPU
/// decoder preference) and `autoplug-continue` (skipping audio parsers/decoders on `video_only`
/// on every GPU, including software/unknown GPUs).
#[inline]
pub(super) fn prefers_playbin(gpu: Option<&RenderGpuInfo>, skip_audio: bool) -> bool {
    skip_audio || prefers_custom_decoder_order(gpu)
}

/// Return value for `decodebin3`/`uridecodebin3`'s `select-stream` signal on `video_only`
/// playback: `0` excludes pure-audio streams, while `-1` defers to GStreamer's default selection.
#[inline]
pub(super) const fn select_stream_decision_video_only(
    stream_type: c_uint,
    audio_mask: c_uint,
    video_mask: c_uint,
) -> c_int {
    if (stream_type & audio_mask) != 0 && (stream_type & video_mask) == 0 { 0 } else { -1 }
}

/// Whether a GLib `GType` name belongs to a GStreamer playback bin whose `autoplug-continue`
/// signal takes `(GstPad*, GstCaps*) -> gboolean`.
#[inline]
pub(super) fn is_autoplug_continue_type_name(name: &str) -> bool {
    matches!(name, "GstURIDecodeBin" | "GstDecodeBin" | "GstParseBin")
}

/// Whether a GLib `GType` name belongs to a GStreamer playback bin whose `select-stream` signal
/// takes `(GstStreamCollection*, GstStream*) -> gint` (excluding elements such as `GstRTSPSrc`,
/// whose `select-stream` signal takes `(guint, GstCaps*)`).
#[inline]
pub(super) fn is_select_stream_type_name(name: &str) -> bool {
    matches!(name, "GstURIDecodeBin3" | "GstDecodeBin3" | "GstPlayBin3")
}

/// Computes a stable index permutation ordering `factory_names` from highest to lowest preference
/// for `gpu`, preserving GStreamer's original rank order among equal-score factories.
///
/// Returns `None` when no reordering is needed (unknown/software GPU, fewer than 2 factories, or
/// already in non-increasing preference order) so `autoplug-sort` can return `NULL` with zero
/// allocation.
pub(super) fn sort_decoder_factory_indices(
    factory_names: &[Option<&str>],
    gpu: Option<&RenderGpuInfo>,
) -> Option<Vec<usize>> {
    if !prefers_custom_decoder_order(gpu) || factory_names.len() < 2 {
        return None;
    }
    let scores: Vec<i32> = factory_names
        .iter()
        .map(|name| name.and_then(|n| score_decoder_factory(n, gpu)).unwrap_or(RANK_NEUTRAL))
        .collect();
    if scores.windows(2).all(|w| w[0] >= w[1]) {
        return None;
    }
    let mut indices: Vec<usize> = (0..factory_names.len()).collect();
    // Break equal-score ties by original index to preserve GStreamer's rank order stably without
    // instantiating `driftsort`.
    rune_core::sort::small_sort_unstable_by(&mut indices, |&a, &b| (scores[b], a) < (scores[a], b));
    Some(indices)
}
