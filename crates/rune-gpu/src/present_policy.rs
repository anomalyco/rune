//! Adapter-specific presentation safeguards for legacy Windows DX12 drivers and software WARP.
//!
//! Two classes of Windows DX12 adapters exhibit blank frames, stale surfaces, or clipped/garbled
//! top-left glyphs under partial-damage redraws, `IDXGISwapChain1::Present1` dirty rectangles
//! (`pDirtyRects`), or mid-session DirectComposition handover:
//! - Legacy Intel Haswell (Gen7.5) and pre-31 Intel DX12 drivers (`major < 31`, including EOL
//!   `20.19.15.x`, `21.20.16.4550`, and WDDM 3.0 `30.0.101.x`), which drop, tear, or corrupt partial
//!   updates on `DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL` swap chains.
//! - Microsoft WARP software fallback (`DeviceType::Cpu` / `0x1414:0x008C`), commonly reached on
//!   legacy non-D3D12 hardware (WDDM 1.x / Direct3D 10.1 GPUs), where both `Present1` partial
//!   dirty rects and mid-session DirectComposition composition swap chains can corrupt output.
//!
//! Additionally, Windows 10 builds earlier than 2004 (`build < 19_041`, e.g. 1903/1909 builds
//! `18362`/`18363`) under DX12 are forced to whole frames when the caller supplies the OS build via
//! `whole_frames_reason_for_build`.
//!
//! Modern Windows 10 (build `>= 19_041`) / Windows 11 hardware adapters (Intel driver `>= 31.*`
//! Skylake+/Iris Xe/Arc, AMD, and NVIDIA) and all non-DX12 backends return `None` /
//! `DxgiFromVisual` with zero behavior change.

/// PCI vendor ID for Intel GPUs.
pub const INTEL_VENDOR_ID: u32 = 0x8086;

/// PCI vendor ID for NVIDIA GPUs.
pub const NVIDIA_VENDOR_ID: u32 = 0x10DE;

/// Whether `device_id` (paired with [`NVIDIA_VENDOR_ID`]) is an NVIDIA Kepler GPU (`GK104`,
/// `GK106`, `GK107`, `GK110`/`GK110B`, `GK208`/`GK208B`, or `GK210`).
///
/// Excludes Fermi (`0x0F00..=0x0FBF`, `0x1040..=0x10FF`, `0x1140..=0x117F`, `0x1200..=0x127F`),
/// Maxwell (`0x1340..`, e.g. `GM108`/`GM107`/`GM20x`), Pascal, Turing, Ampere, Ada, and Blackwell.
pub const fn is_nvidia_kepler_device_id(device_id: u32) -> bool {
    matches!(
        device_id,
        0x0FC0..=0x0FFF // GK107 / GK107M / GK107GLM (e.g. GTX 650 0x0FC6, GT 640/740, Quadro K600/K2000)
            | 0x1000..=0x103F // GK110 / GK110B / GK210 (e.g. GTX 780/Titan, Quadro K6000, Tesla K20/K40/K80)
            | 0x1180..=0x11BF // GK104 / GK104M / GK104GL (e.g. GTX 670/680/760/770, Quadro K4200/K5000)
            | 0x11C0..=0x11FF // GK106 / GK106M / GK106GL (e.g. GTX 650 Ti/660, Quadro K4000)
            | 0x1280..=0x12BF // GK208 / GK208B / GK208M (e.g. GT 630/710/720/730, 920M)
    )
}

/// Whether `info` describes an NVIDIA Kepler GPU running on Mesa's `NVK` Vulkan driver.
///
/// Rune's native Vulkan backend currently populates `info.driver` as `"Vulkan"` and keeps
/// `VkPhysicalDeviceProperties::deviceName` in `info.name` (where Mesa `NVK` appends
/// `"(NVK ...)"`), while `VK_KHR_driver_properties` callers also report `driver = "NVK"` or an
/// `NVK` token in `driver_info`. Matching `NVK` as an ASCII word keeps the proprietary NVIDIA
/// Vulkan driver, non-Vulkan backends, and Maxwell+ `NVK` GPUs unaffected.
pub fn is_nvidia_kepler_nvk(info: &crate::AdapterInfo) -> bool {
    info.backend == crate::Backend::Vulkan
        && info.vendor == NVIDIA_VENDOR_ID
        && is_nvidia_kepler_device_id(info.device)
        && (info.driver.eq_ignore_ascii_case("nvk")
            || has_ascii_word_ignore_case(&info.name, "nvk")
            || has_ascii_word_ignore_case(&info.driver_info, "nvk"))
}

/// Whether `info` describes an NVIDIA Kepler GPU running on the proprietary (non-`NVK`) Vulkan
/// driver (the legacy `470.xx` / Vulkan 1.2 branch).
pub fn is_nvidia_kepler_proprietary_vulkan(info: &crate::AdapterInfo) -> bool {
    info.backend == crate::Backend::Vulkan
        && info.vendor == NVIDIA_VENDOR_ID
        && is_nvidia_kepler_device_id(info.device)
        && !is_nvidia_kepler_nvk(info)
}

/// Whether `info` must disable content-local `SpatialNode` emission (along with the pure-scroll
/// and persistent `ChunkArena` fast paths it drives) and paint flat `spatial_id = 0` instances.
///
/// On NVIDIA Kepler GPUs running the legacy proprietary `470.xx` Vulkan 1.2 driver (for example
/// GeForce GTX 780 on `470.256.02`), scrolling `clip_rounded` images with `SpatialNode` active
/// can leave duplicated ghost copies until a full resize redraw (#13930). Disabling `SpatialNode`
/// keeps full Vulkan GPU rendering and `PaintKeep` enabled while routing frames through the flat
/// `prepare_ui` upload path.
pub fn disables_spatial_nodes(info: &crate::AdapterInfo) -> bool {
    is_nvidia_kepler_proprietary_vulkan(info)
}

/// PCI vendor ID for Microsoft's WARP software rasterizer (`Microsoft Basic Render Driver`).
const WARP_VENDOR_ID: u32 = 0x1414;

/// PCI device ID for Microsoft's WARP software rasterizer (`Microsoft Basic Render Driver`).
const WARP_DEVICE_ID: u32 = 0x008C;

/// Lowest Intel Windows WDDM/DX12 driver major version allowed to use partial frames and DX12
/// `Present1` `pDirtyRects` (matching the `31.x` baseline for sub-4-byte texture copies and D3D12
/// placed suballocation; `1..31` drivers are forced to whole frames).
pub const MIN_INTEL_DX12_PARTIAL_PRESENT_MAJOR: u16 = 31;

/// Lowest Windows build number allowed to use partial frames and DX12 `Present1` `pDirtyRects`
/// (Windows 10 2004 / 20H1 is `19_041`; 1903/1909 builds `18362`/`18363` are gated to whole frames).
pub const MIN_WINDOWS_DX12_PARTIAL_PRESENT_BUILD: u32 = 19_041;

/// Lowest Intel Windows DX12 driver major version allowed to run GPU Windfoil glyph-atlas fills
/// and the multi-root-signature compact glyph pipeline.
const MIN_INTEL_DX12_GPU_GLYPH_FILL_MAJOR: u16 = 27;

/// Lowest Intel Windows DX12 driver major version allowed to issue sub-4-byte (`R8Unorm`)
/// texture-to-texture `CopyTextureRegion` copies on non-legacy Intel PCI IDs.
const MIN_INTEL_DX12_SUB4BYTE_T2T_COPY_MAJOR: u16 = 31;

/// Environment variable overriding [`dx12_uses_cpu_glyph_atlas_fills`] (`"0"` disables CPU glyph
/// atlas fills on DX12; `"1"` forces them on).
pub const DX12_CPU_GLYPH_FILL_ENV: &str = "RUNE_DX12_CPU_GLYPH_FILL";

/// Parses a Windows DX12 driver version formatted by `wgpu-hal` as `a.b.c.d` (from
/// `IDXGIAdapter::CheckInterfaceSupport(&IDXGIDevice::IID)`).
///
/// Rejects empty strings, signs, non-digit characters, overflows, and strings that do not contain
/// exactly four dot-separated `u16` components.
pub fn parse_dx12_driver_version(driver: &str) -> Option<[u16; 4]> {
    let trimmed = driver.trim();
    let mut parts = trimmed.split('.');
    let mut out = [0u16; 4];
    for slot in &mut out {
        let part = parts.next()?;
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        *slot = part.parse::<u16>().ok()?;
    }
    parts.next().is_none().then_some(out)
}

/// Extracts the Windows DX12 `a.b.c.d` driver version from `info.driver` or `info.driver_info`.
///
/// `wgpu-hal` populates `info.driver` (with empty `driver_info`), whereas Rune's direct DX12
/// backend populates `info.driver_info` (with empty `driver`). Prefers a non-zero major version
/// (`major >= 1`) when either field reports `"0.0.0.0"`.
pub fn dx12_driver_version(info: &crate::AdapterInfo) -> Option<[u16; 4]> {
    let from_driver = parse_dx12_driver_version(&info.driver);
    if matches!(from_driver, Some([major, ..]) if major >= 1) {
        return from_driver;
    }
    let from_info = parse_dx12_driver_version(&info.driver_info);
    if matches!(from_info, Some([major, ..]) if major >= 1) {
        return from_info;
    }
    from_driver.or(from_info)
}

/// Whether `driver` names a legacy Intel Windows DX12 driver (`1 <= major < 31`, such as
/// `20.19.15.5126`, `21.20.16.4550`, `30.0.101.1934`, or `10.18.15.4248`).
///
/// Treats `"0.0.0.0"` (used by `wgpu-hal` when `CheckInterfaceSupport` fails) and unparseable
/// strings as unknown (`false`) so modern Intel adapters never trip a false positive.
pub fn is_legacy_intel_dx12_driver(driver: &str) -> bool {
    matches!(
        parse_dx12_driver_version(driver),
        Some([major, ..]) if major >= 1 && major < MIN_INTEL_DX12_PARTIAL_PRESENT_MAJOR
    )
}

/// Whether `device_id` (paired with [`INTEL_VENDOR_ID`]) is an Intel 4th-generation Haswell
/// (Gen7.5) GPU, including desktop/mobile GT1/GT2/GT3 (`0x04xx`, e.g. HD 4600 `0x0412`/`0x0416`),
/// ULT (`0x0Axx`), SDV (`0x0Cxx`), and Crystal Well (`0x0Dxx`, e.g. Iris Pro 5200).
pub const fn is_intel_haswell_device_id(device_id: u32) -> bool {
    matches!(
        device_id,
        0x0402 | 0x0406 | 0x040A | 0x040B | 0x040E
            | 0x0412 | 0x0416 | 0x041A | 0x041B | 0x041E
            | 0x0422 | 0x0426 | 0x042A | 0x042B | 0x042E
            | 0x0A02 | 0x0A06 | 0x0A0A | 0x0A0B | 0x0A0E
            | 0x0A12 | 0x0A16 | 0x0A1A | 0x0A1B | 0x0A1E
            | 0x0A22 | 0x0A26 | 0x0A2A | 0x0A2B | 0x0A2E
            | 0x0C02 | 0x0C06 | 0x0C0A | 0x0C0B | 0x0C0E
            | 0x0C12 | 0x0C16 | 0x0C1A | 0x0C1B | 0x0C1E
            | 0x0C22 | 0x0C26 | 0x0C2A | 0x0C2B | 0x0C2E
            | 0x0D02 | 0x0D06 | 0x0D0A | 0x0D0B | 0x0D0E
            | 0x0D12 | 0x0D16 | 0x0D1A | 0x0D1B | 0x0D1E
            | 0x0D22 | 0x0D26 | 0x0D2A | 0x0D2B | 0x0D2E
    )
}

/// Whether `info` describes a Windows DX12 WARP software rasterizer adapter (`DeviceType::Cpu` or
/// Microsoft's `0x1414:0x008C` Basic Render Driver PCI ID).
pub fn is_dx12_warp(info: &crate::AdapterInfo) -> bool {
    info.backend == crate::Backend::Dx12
        && (info.device_type == crate::DeviceType::Cpu
            || (info.vendor == WARP_VENDOR_ID && info.device == WARP_DEVICE_ID))
}

/// Whether `info` describes a legacy Intel Windows DX12 adapter (Haswell Gen7.5 PCI device ID or
/// Intel DX12 driver version `< 31.*`).
pub fn is_legacy_intel_dx12(info: &crate::AdapterInfo) -> bool {
    info.backend == crate::Backend::Dx12
        && info.vendor == INTEL_VENDOR_ID
        && (is_intel_haswell_device_id(info.device)
            || matches!(
                dx12_driver_version(info),
                Some([major, ..]) if (1..MIN_INTEL_DX12_PARTIAL_PRESENT_MAJOR).contains(&major)
            ))
}

/// Whether `info` is a pre-27 or Haswell Intel Windows DX12 adapter.
///
/// Requires `major >= 1` so `"0.0.0.0"` (unknown driver version) on modern Intel GPUs never trips
/// a false positive.
fn is_pre_27_or_haswell_intel_dx12(info: &crate::AdapterInfo) -> bool {
    info.backend == crate::Backend::Dx12
        && info.vendor == INTEL_VENDOR_ID
        && (matches!(
            dx12_driver_version(info),
            Some([major, ..]) if (1..MIN_INTEL_DX12_GPU_GLYPH_FILL_MAJOR).contains(&major)
        ) || is_intel_haswell_device_id(info.device))
}

/// Whether `info` disables sub-4-byte (`R8Unorm`) texture-to-texture `CopyTextureRegion` copies
/// for glyph atlas page growth and shrink on legacy Intel DX12 GPUs (Gen7–Gen11 PCI IDs or driver
/// major `1..31`), routing page growth through buffer-to-texture `resend_page` uploads instead.
pub fn dx12_disables_sub4byte_t2t_copy(info: &crate::AdapterInfo) -> bool {
    info.backend == crate::Backend::Dx12
        && info.vendor == INTEL_VENDOR_ID
        && (is_legacy_intel_igpu_device_id(info.device)
            || matches!(
                dx12_driver_version(info),
                Some([major, ..]) if (1..MIN_INTEL_DX12_SUB4BYTE_T2T_COPY_MAJOR).contains(&major)
            ))
}

/// Whether `info` rasterizes Windfoil glyph atlas masks on the CPU (avoiding `R8Unorm`
/// `RENDER_ATTACHMENT` GPU `FillPass` writes), honoring an explicit `RUNE_DX12_CPU_GLYPH_FILL`
/// override (`env_override`) on DX12 adapters.
pub fn dx12_uses_cpu_glyph_atlas_fills_with(
    info: &crate::AdapterInfo,
    env_override: Option<bool>,
) -> bool {
    if info.backend != crate::Backend::Dx12 {
        return false;
    }
    if let Some(explicit) = env_override {
        return explicit;
    }
    is_pre_27_or_haswell_intel_dx12(info)
}

/// Resolves [`dx12_uses_cpu_glyph_atlas_fills_with`] using the process's
/// [`DX12_CPU_GLYPH_FILL_ENV`] (`RUNE_DX12_CPU_GLYPH_FILL=0|1`) environment override, if set.
pub fn dx12_uses_cpu_glyph_atlas_fills(info: &crate::AdapterInfo) -> bool {
    let env_val = rune_core::env::var(DX12_CPU_GLYPH_FILL_ENV);
    dx12_uses_cpu_glyph_atlas_fills_with(info, parse_bool_override(env_val.as_deref()))
}

/// Whether `info` disables the 2-group compact glyph pipeline so early WDDM 2.x Intel DX12
/// drivers (pre-27 or Haswell) stay on the 1-group wide `128 B` `uber` pipeline.
pub fn dx12_disables_compact_glyphs(info: &crate::AdapterInfo) -> bool {
    is_pre_27_or_haswell_intel_dx12(info)
}

/// Whether `info` disables the 2-group compact glyph pipeline on Linux Vulkan Qualcomm Adreno
/// (Mesa Turnip) adapters for the given target OS (`is_linux`).
///
/// Mesa Turnip promotes the `4 KiB` (256 `vec4`) compact glyph style uniform buffer into the
/// vertex shader constant file via early-preamble `ldc.k` writes reaching `c256` or beyond. Prior
/// to Mesa MR !47044 (`QCTDD11168486_ep_ldc_k_sync`, targeting Mesa 27.0), switching the next draw
/// to a vertex shader with a smaller constant length corrupts those constants and drops glyphs.
///
/// Scoped to `is_linux` so Android proprietary Adreno drivers (which share [`QUALCOMM_VENDOR_ID`])
/// and non-Vulkan backends (such as Windows DX12 on Adreno X1) stay unaffected. Rune's native
/// Vulkan backend does not yet populate Mesa's driver version in `AdapterInfo::driver_info`, so all
/// Linux Vulkan Qualcomm adapters conservatively stay on the wide `128 B` glyph pipeline.
pub fn vulkan_disables_compact_glyphs_for_target(
    info: &crate::AdapterInfo,
    is_linux: bool,
) -> bool {
    is_linux && info.backend == crate::Backend::Vulkan && info.vendor == QUALCOMM_VENDOR_ID
}

/// Whether `info` disables the 2-group compact glyph pipeline on Linux Vulkan Qualcomm Adreno
/// (Mesa Turnip) adapters, delegating to [`vulkan_disables_compact_glyphs_for_target`] with
/// `cfg!(target_os = "linux")`.
pub fn vulkan_disables_compact_glyphs(info: &crate::AdapterInfo) -> bool {
    vulkan_disables_compact_glyphs_for_target(info, cfg!(target_os = "linux"))
}

/// Whether `info` disables the 2-group `24 B` compact glyph pipeline due to a known driver quirk
/// ([`dx12_disables_compact_glyphs`] or [`vulkan_disables_compact_glyphs`]), keeping glyphs on the
/// wide `128 B` pipeline.
pub fn disables_compact_glyphs(info: &crate::AdapterInfo) -> bool {
    dx12_disables_compact_glyphs(info) || vulkan_disables_compact_glyphs(info)
}

/// Returns the static diagnostic reason when `(info, build)` requires whole-frame redraws and
/// whole-frame presents (disabling partial damage and DX12 `Present1` `pDirtyRects`), or `None`
/// when partial presentation is safe.
///
/// Adapter-level reasons (`"dx12 warp"`, `"legacy intel dx12"`) take precedence over the Windows 10
/// pre-2004 build guard (`build < MIN_WINDOWS_DX12_PARTIAL_PRESENT_BUILD`). Passing `None`, a build
/// `>= 19_041`, or any non-DX12 backend never triggers the OS-build guard.
pub fn whole_frames_reason_for_build(
    info: &crate::AdapterInfo,
    build: Option<u32>,
) -> Option<&'static str> {
    if is_dx12_warp(info) {
        Some("dx12 warp")
    } else if is_legacy_intel_dx12(info) {
        Some("legacy intel dx12")
    } else if info.backend == crate::Backend::Dx12
        && build.is_some_and(|b| b < MIN_WINDOWS_DX12_PARTIAL_PRESENT_BUILD)
    {
        Some("win10 pre-2004 dx12")
    } else {
        None
    }
}

/// Returns the static diagnostic reason when `info` requires whole-frame redraws and whole-frame
/// presents (disabling partial damage and DX12 `Present1` `pDirtyRects`), or `None` when partial
/// presentation is safe.
///
/// Delegates to [`whole_frames_reason_for_build`] with `None` so adapter-level checks stay pure and
/// independent of the host OS build; Windows surface setup passes the cached `RtlGetVersion` build
/// to [`whole_frames_reason_for_build`].
pub fn whole_frames_reason(info: &crate::AdapterInfo) -> Option<&'static str> {
    whole_frames_reason_for_build(info, None)
}

/// Whether `info` forces whole-frame redraws and whole-frame presents.
pub fn forces_whole_frames(info: &crate::AdapterInfo) -> bool {
    whole_frames_reason(info).is_some()
}

/// Whether a software WARP Windows DX12 handover should prefer a plain HWND swap chain
/// (`DxgiFromHwnd`) given the parsed `WGPU_DX12_PRESENTATION_SYSTEM` override
/// (`wgpu::Dx12SwapchainKind::from_env()`).
///
/// Honors an explicit `WGPU_DX12_PRESENTATION_SYSTEM=visual` opt-in; when unset (or `hwnd`),
/// WARP uses a plain HWND swap chain to avoid DirectComposition corruption on legacy WDDM 1.x
/// display drivers.
pub const fn warp_handover_prefers_hwnd(env_override: Option<crate::Dx12SwapchainKind>) -> bool {
    !matches!(env_override, Some(crate::Dx12SwapchainKind::DxgiFromVisual))
}

/// Selects the DX12 swap-chain presentation system for an opaque Windows `Cpu -> Gpu` handover
/// once the resolved adapter is known, honoring any explicit `WGPU_DX12_PRESENTATION_SYSTEM`
/// override (`env_override`).
///
/// Hardware GPUs remain on DirectComposition (`DxgiFromVisual`); DX12 WARP defaults to a plain
/// HWND swap chain (`DxgiFromHwnd`) unless the caller explicitly forces `visual`.
pub fn dx12_handover_swapchain_kind(
    info: &crate::AdapterInfo,
    env_override: Option<crate::Dx12SwapchainKind>,
) -> crate::Dx12SwapchainKind {
    if let Some(explicit) = env_override {
        return explicit;
    }
    if is_dx12_warp(info) {
        crate::Dx12SwapchainKind::DxgiFromHwnd
    } else {
        crate::Dx12SwapchainKind::DxgiFromVisual
    }
}

/// Environment variable overriding [`outline_gliding_for_adapter`] (`"0"` / `"false"` / `"off"` /
/// `"no"` disables fixed-scale outline glides; `"1"` / `"true"` / `"on"` / `"yes"` forces them on).
pub const OUTLINE_GLIDE_ENV: &str = "RUNE_OUTLINE_GLIDE";

/// Whether `text` contains `word` as an ASCII alphanumeric token (case-insensitive), so `"arc"`,
/// `"xe2"`, `"xe3"`, and `"warp"` match whole tokens without matching substrings inside unrelated
/// words.
fn has_ascii_word_ignore_case(text: &str, word: &str) -> bool {
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .any(|token| token.eq_ignore_ascii_case(word))
}

/// Whether `device_id` (paired with [`INTEL_VENDOR_ID`]) is a legacy Intel Gen7–Gen11 integrated
/// GPU (Ivy Bridge, Haswell, Broadwell/Cherryview, Skylake/Apollo Lake, Kaby/Coffee/Whiskey/Comet/
/// Amber/Gemini Lake, or Ice/Elkhart/Jasper Lake).
pub const fn is_legacy_intel_igpu_device_id(device_id: u32) -> bool {
    is_intel_haswell_device_id(device_id)
        || matches!(
            device_id,
            0x0150..=0x016F // Gen7 Ivy Bridge
                | 0x1600..=0x16FF // Gen8 Broadwell
                | 0x22B0..=0x22B3 // Gen8 Cherryview / Braswell
                | 0x1900..=0x19FF // Gen9 Skylake
                | 0x5A84..=0x5A85 // Gen9 Apollo Lake
                | 0x5900..=0x59FF // Gen9.5 Kaby Lake / Amber Lake (HD 610/615/620/630, Iris Plus 640/650)
                | 0x3E90..=0x3EFF // Gen9.5 Coffee Lake / Whiskey Lake (UHD 610/620/630, Iris Plus 655)
                | 0x9B00..=0x9BFF // Gen9.5 Comet Lake (UHD 610/630)
                | 0x3184..=0x3185 // Gen9.5 Gemini Lake (UHD 600/605)
                | 0x87C0 | 0x87CA // Gen9.5 Amber Lake / Whiskey Lake
                | 0x8A50..=0x8A7F // Gen11 Ice Lake (Iris Plus / UHD)
                | 0x4540..=0x457F // Gen11 Elkhart Lake
                | 0x4E50..=0x4E7F // Gen11 Jasper Lake
        )
}

/// Case-insensitive ASCII substring search without allocation.
fn contains_ascii_ignore_case(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack
        .as_bytes()
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle.as_bytes()))
}

/// Whether `info` describes a low-fill-rate Intel integrated GPU (Gen7–Gen12 Xe-LP: HD,
/// UHD 6xx/7xx, bare UHD Graphics, Iris Plus/Pro, Iris Xe, and non-Arc Intel Graphics) where
/// per-pixel Windfoil outline evaluation during fixed-scale glides saturates fragment throughput.
///
/// High-tier Intel integrated GPUs (`Arc`, `Xe2`, `Xe3`), all discrete Intel GPUs (including
/// discrete Arc), Apple Silicon, NVIDIA, and AMD adapters return `false`.
pub fn is_low_fill_rate_intel_igpu(info: &crate::AdapterInfo) -> bool {
    if info.vendor != INTEL_VENDOR_ID || info.device_type != crate::DeviceType::IntegratedGpu {
        return false;
    }
    !(has_ascii_word_ignore_case(&info.name, "arc")
        || has_ascii_word_ignore_case(&info.name, "xe2")
        || has_ascii_word_ignore_case(&info.name, "xe3"))
}

/// Known software rasterizer name/driver substrings, including WebGL/ANGLE and headless
/// `DeviceType::Other` adapter strings on native and wasm32.
const SOFTWARE_RASTERIZER_SUBSTRINGS: &[&str] = &[
    "swiftshader",
    "llvmpipe",
    "lavapipe",
    "softpipe",
    "swrast",
    "microsoft basic render",
    "mesa offscreen",
    "software renderer",
    "software rasterizer",
];

fn has_software_rasterizer_name(text: &str) -> bool {
    !text.is_empty()
        && (SOFTWARE_RASTERIZER_SUBSTRINGS
            .iter()
            .any(|token| contains_ascii_ignore_case(text, token))
            || has_ascii_word_ignore_case(text, "warp"))
}

fn is_software_rasterizer(info: &crate::AdapterInfo) -> bool {
    let named =
        has_software_rasterizer_name(&info.name) || has_software_rasterizer_name(&info.driver);
    #[cfg(not(target_arch = "wasm32"))]
    {
        named || crate::pick::is_software_info(info)
    }
    #[cfg(target_arch = "wasm32")]
    {
        named || info.device_type == crate::DeviceType::Cpu || is_dx12_warp(info)
    }
}

/// Parses a boolean environment-variable override (`1/true/on/yes` or `0/false/off/no`).
fn parse_bool_override(raw: Option<&str>) -> Option<bool> {
    let trimmed = raw?.trim();
    if trimmed.eq_ignore_ascii_case("1")
        || trimmed.eq_ignore_ascii_case("true")
        || trimmed.eq_ignore_ascii_case("on")
        || trimmed.eq_ignore_ascii_case("yes")
    {
        Some(true)
    } else if trimmed.eq_ignore_ascii_case("0")
        || trimmed.eq_ignore_ascii_case("false")
        || trimmed.eq_ignore_ascii_case("off")
        || trimmed.eq_ignore_ascii_case("no")
    {
        Some(false)
    } else {
        None
    }
}

/// Parses an explicit [`OUTLINE_GLIDE_ENV`] (`RUNE_OUTLINE_GLIDE`) override value.
pub fn parse_outline_glide_override(raw: Option<&str>) -> Option<bool> {
    parse_bool_override(raw)
}

/// PCI/Khronos vendor ID for Qualcomm Adreno mobile GPUs.
pub const QUALCOMM_VENDOR_ID: u32 = 0x5143;

/// PCI/Khronos vendor ID for ARM Mali / Immortalis mobile GPUs.
pub const ARM_VENDOR_ID: u32 = 0x13B5;

/// PCI/Khronos vendor ID for Imagination PowerVR mobile GPUs.
pub const IMAGINATION_VENDOR_ID: u32 = 0x1010;

/// Whether `info` describes a mobile tile-based GPU (Qualcomm Adreno, ARM Mali / Immortalis,
/// Imagination PowerVR, or Samsung Xclipse) where per-pixel Windfoil outline evaluation during
/// fixed-scale glides saturates fragment throughput and memory bandwidth.
pub fn is_mobile_gpu(info: &crate::AdapterInfo) -> bool {
    matches!(
        info.vendor,
        QUALCOMM_VENDOR_ID | ARM_VENDOR_ID | IMAGINATION_VENDOR_ID
    ) || contains_ascii_ignore_case(&info.name, "adreno")
        || has_ascii_word_ignore_case(&info.name, "mali")
        || has_ascii_word_ignore_case(&info.name, "immortalis")
        || contains_ascii_ignore_case(&info.name, "powervr")
        || contains_ascii_ignore_case(&info.name, "xclipse")
}

/// Whether fixed-scale text glides (translation/scroll/`RigidGlide`) should evaluate per-pixel
/// Windfoil outlines (`Emit::Outline`) on `info`, honoring an explicit `RUNE_OUTLINE_GLIDE`
/// override (`env_override`).
///
/// Defaults to `true` on desktop Apple Silicon, discrete GPUs, high-tier Intel Arc/Xe2/Xe3
/// integrated GPUs, and desktop AMD/NVIDIA adapters; returns `false` on mobile targets
/// (Android / iOS), mobile GPUs (Qualcomm Adreno, ARM Mali / Immortalis, PowerVR, Xclipse),
/// Gen7–Gen12 Xe-LP Intel integrated GPUs (HD, UHD 6xx/7xx, bare UHD, Iris Plus/Pro, Iris Xe,
/// and non-Arc Intel Graphics), and software/CPU rasterizers so fixed-scale glides stay on cached
/// atlas quads (`Emit::Atlas` / `TextQuads`) while actual scale motion still evaluates outlines.
pub fn outline_gliding_for_adapter_with(
    info: &crate::AdapterInfo,
    env_override: Option<bool>,
) -> bool {
    if let Some(explicit) = env_override {
        return explicit;
    }
    if cfg!(any(target_os = "android", target_os = "ios")) {
        return false;
    }
    !is_software_rasterizer(info)
        && !is_low_fill_rate_intel_igpu(info)
        && !is_mobile_gpu(info)
}

/// Resolves [`outline_gliding_for_adapter_with`] using the process's [`OUTLINE_GLIDE_ENV`]
/// (`RUNE_OUTLINE_GLIDE=0|1`) environment override, if set.
pub fn outline_gliding_for_adapter(info: &crate::AdapterInfo) -> bool {
    let env_val = rune_core::env::var(OUTLINE_GLIDE_ENV);
    outline_gliding_for_adapter_with(info, parse_outline_glide_override(env_val.as_deref()))
}

/// First macOS major version (macOS 13 Ventura, matching `LSMinimumSystemVersion = 13.0`) where
/// Intel Metal GPUs are defensively routed to `CpuPainter` under `CpuFirst::Auto` when no healthy
/// non-Intel Metal GPU is present.
pub const MIN_MACOS_INTEL_CPU_FALLBACK_MAJOR: u32 = 13;

/// Whether a macOS Metal adapter should be deferred to `CpuPainter` under `CpuFirst::Auto`.
///
/// On `macOS >= 13` (covering macOS 13, 14, 15, and 26+), Intel Metal drivers (including
/// `AppleIntelICLGraphicsMTLDriver 24.5.9` on `MacBookPro16,2`, macOS 15.8.4, macOS 26, and
/// OCLP-patched Intel Macs) can fault inside `IGRenderClearEncoder::writePSState` during render
/// command encoder setup (Refs `anomalyco/opencode#72889`). Intel Ice Lake (Iris Plus) and UHD 630
/// report `MTLGPUFamily::Metal3`, so `has_metal3` does not exempt Intel GPUs here. Apple Silicon
/// (`MTLGPUFamily::Apple1`), AMD Radeon GPUs, `macOS < 13`, and explicit `CpuFirst::Off` /
/// `CpuFirst::Gpu` (`prefer-gpu`) / `WGPU_ADAPTER_NAME` overrides stay on Metal.
pub fn should_prefer_cpu_for_macos_gpu(
    macos_major: u32,
    adapter_name: &str,
    is_apple_silicon: bool,
    has_metal3: bool,
) -> bool {
    let _ = has_metal3;
    macos_major >= MIN_MACOS_INTEL_CPU_FALLBACK_MAJOR
        && !is_apple_silicon
        && !has_ascii_word_ignore_case(adapter_name, "amd")
        && !has_ascii_word_ignore_case(adapter_name, "radeon")
        && has_ascii_word_ignore_case(adapter_name, "intel")
}

/// Environment variable selecting Rune's startup CPU-first mode (`0`/`off`, `only`, `auto`,
/// `gpu`/`prefer-gpu`), mirrored here so `rune-gpu` follows `rune_host::CpuFirst::parse_env`
/// without depending on `rune-host`.
pub const CPU_FIRST_ENV: &str = "RUNE_CPU_FIRST";

/// Parses whether an explicit [`CPU_FIRST_ENV`] (`RUNE_CPU_FIRST`) override defers Intel Metal
/// GPUs on `macOS >= 13`.
///
/// Matches `rune_host::CpuFirst::parse_env` paired with `defers_intel_macos`:
/// - `"auto"` returns `Some(true)`.
/// - `"gpu"`, `"prefer-gpu"`, `"off"`, `"0"`, and `"only"` return `Some(false)`.
/// - Unset, empty, or unrecognized values return `None`, leaving the caller's default (`true` for
///   `CpuFirst::Auto`, `false` otherwise) in effect.
pub fn parse_macos_intel_defer_override(raw: Option<&str>) -> Option<bool> {
    let trimmed = raw?.trim();
    if trimmed.eq_ignore_ascii_case("auto") {
        Some(true)
    } else if trimmed == "0"
        || trimmed.eq_ignore_ascii_case("off")
        || trimmed.eq_ignore_ascii_case("gpu")
        || trimmed.eq_ignore_ascii_case("prefer-gpu")
        || trimmed.eq_ignore_ascii_case("only")
    {
        Some(false)
    } else {
        None
    }
}

/// Resolves whether Intel Metal GPUs on `macOS >= 13` are deprioritized for `default_defer`
/// (`true` only under `CpuFirst::Auto`) and an optional [`CPU_FIRST_ENV`] override (which wins
/// when recognized). `macOS < 13` stays unchanged.
pub fn defer_macos_intel_for(default_defer: bool, env_val: Option<&str>) -> bool {
    parse_macos_intel_defer_override(env_val).unwrap_or(default_defer)
}

/// Picks the preferred Metal device index among `candidates` (`(unified_memory, deferred)`).
///
/// When `defer_intel` is `true` (resolved `CpuFirst::Auto`), keeps non-deferred GPUs ahead of
/// Intel GPUs deferred on `macOS >= 13` (so dual-GPU Macs such as `MacBookPro16,1` choose AMD
/// Radeon Pro instead of Intel UHD 630) while honoring `prefer_integrated` within each tier and
/// falling back to deferred devices when none are healthy. When `defer_intel` is `false` (for
/// example, explicit `CpuFirst::Gpu` / `RUNE_CPU_FIRST=gpu` / `prefer-gpu` or `CpuFirst::Off` /
/// `RUNE_CPU_FIRST=off` / `0`), ignores `deferred` and honors `prefer_integrated` directly so
/// dual-GPU low-power requests select Intel again.
pub fn pick_preferred_macos_metal_index(
    candidates: &[(bool, bool)],
    prefer_integrated: bool,
    defer_intel: bool,
) -> Option<usize> {
    if defer_intel {
        if let Some(index) = candidates
            .iter()
            .position(|&(unified, deferred)| !deferred && unified == prefer_integrated)
            .or_else(|| candidates.iter().position(|&(_, deferred)| !deferred))
        {
            return Some(index);
        }
    }
    candidates
        .iter()
        .position(|&(unified, _)| unified == prefer_integrated)
        .or_else(|| (!candidates.is_empty()).then_some(0))
}

#[cfg(test)]
#[path = "present_policy_tests.rs"]
mod tests;
