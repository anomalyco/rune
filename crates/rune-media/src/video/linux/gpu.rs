//! Pure-Rust render-GPU video decoder scoring for hybrid Linux machines.
//!
//! Keeps GStreamer's default factory ranks untouched on unknown or software GPUs, and aligns
//! hardware decoder preference (`nv*dec`, `varenderD<minor>*`, `va*dec`) with Rune's active
//! Vulkan render GPU so decoded dmabufs land on the same GPU that samples them.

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
