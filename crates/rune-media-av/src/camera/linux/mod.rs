//! Linux camera permission, V4L2 device enumeration, and live GStreamer capture into
//! [`NativeSurface`](crate::NativeSurface).
//!
//! Discovery checks `/sys/class/video4linux` and verifies each node via V4L2 `VIDIOC_QUERYCAP`
//! (`V4L2_CAP_VIDEO_CAPTURE` with `V4L2_CAP_DEVICE_CAPS`), skipping metadata-only companion nodes
//! (such as `/dev/video1` on UVC webcams). Live capture reuses the crate's runtime-loaded
//! (`dlopen`) GStreamer 1.0 bindings (`v4l2src`, falling back to `pipewiresrc` when no device ID
//! is requested and no V4L2 capture node exists) without requiring link-time GStreamer libraries.

#[cfg(target_os = "linux")]
mod stream;

use super::{CameraDevice, CameraError, CameraPosition, clean_device_string};
use std::fmt::Write as _;

/// `V4L2_CAP_VIDEO_CAPTURE` from `<linux/videodev2.h>`.
pub(in crate::camera) const V4L2_CAP_VIDEO_CAPTURE: u32 = 0x0000_0001;
/// `V4L2_CAP_META_CAPTURE` from `<linux/videodev2.h>`.
#[cfg(test)]
pub(in crate::camera) const V4L2_CAP_META_CAPTURE: u32 = 0x0080_0000;
/// `V4L2_CAP_DEVICE_CAPS` from `<linux/videodev2.h>`.
pub(in crate::camera) const V4L2_CAP_DEVICE_CAPS: u32 = 0x8000_0000;

/// Standard fallback camera resolutions used to rank closest-match GStreamer caps tiers when the
/// requested resolution is not matched verbatim.
const STANDARD_SIZES: [(u32, u32); 5] = [
    (320, 240),
    (640, 480),
    (1280, 720),
    (1920, 1080),
    (3840, 2160),
];

/// Returns the capability bitmask that applies to this specific `/dev/videoN` node.
pub(in crate::camera) const fn effective_v4l2_caps(capabilities: u32, device_caps: u32) -> u32 {
    if (capabilities & V4L2_CAP_DEVICE_CAPS) != 0 {
        device_caps
    } else {
        capabilities
    }
}

/// Returns `true` when the queried V4L2 node supports single-planar video capture.
pub(in crate::camera) const fn is_video_capture_caps(capabilities: u32, device_caps: u32) -> bool {
    (effective_v4l2_caps(capabilities, device_caps) & V4L2_CAP_VIDEO_CAPTURE) != 0
}

/// Parses the numeric suffix of a `/sys/class/video4linux/video<N>` entry name.
pub(in crate::camera) fn parse_video_node_index(entry_name: &str) -> Option<u32> {
    let suffix = entry_name.strip_prefix("video")?;
    if suffix.is_empty() || !suffix.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    suffix.parse::<u32>().ok()
}

/// Returns `true` when `path` is a canonical `/dev/video<N>` capture device path (no traversal,
/// trailing components, interior whitespace, or leading zeros such as `/dev/video00`).
pub(in crate::camera) fn validate_linux_device_path(path: &str) -> bool {
    let Some(node) = path.strip_prefix("/dev/") else {
        return false;
    };
    let Some(idx) = parse_video_node_index(node) else {
        return false;
    };
    let digits = if idx == 0 {
        1
    } else {
        idx.ilog10() as usize + 1
    };
    node.len() == "video".len() + digits
}

/// Cleans the contents of `/sys/class/video4linux/video<N>/name`.
pub(in crate::camera) fn parse_sysfs_name(raw: &str) -> Option<String> {
    let cleaned = clean_device_string(raw);
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

/// Decodes a fixed-size NUL-terminated V4L2 string buffer (such as `v4l2_capability.card`).
pub(in crate::camera) fn parse_cstr_bytes(bytes: &[u8]) -> Option<String> {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    let text = String::from_utf8_lossy(&bytes[..end]);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

/// Builds a [`CameraDevice`] from probed sysfs + V4L2 fields, returning `None` for non-capture
/// (for example metadata-only) nodes.
pub(in crate::camera) fn build_linux_camera_device(
    node_name: &str,
    sysfs_name: Option<&str>,
    card_bytes: &[u8],
    capabilities: u32,
    device_caps: u32,
    is_default: bool,
) -> Option<CameraDevice> {
    if !is_video_capture_caps(capabilities, device_caps) {
        return None;
    }
    let id = format!("/dev/{node_name}");
    let name = sysfs_name
        .and_then(parse_sysfs_name)
        .or_else(|| parse_cstr_bytes(card_bytes))
        .unwrap_or_else(|| id.clone());
    Some(CameraDevice::new(
        id,
        name,
        is_default,
        CameraPosition::Unknown,
    ))
}

/// Idempotent teardown state for a Linux GStreamer camera capture pipeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::camera) enum TeardownState {
    /// Pipeline is open and may still hold streaming threads or quarantined DMA-BUF samples.
    Active,
    /// Pipeline confirmed `GST_STATE_NULL`; quarantined samples were released.
    Stopped,
    /// Pipeline failed to confirm `GST_STATE_NULL`; quarantined samples remain retained and must
    /// never be drained on a subsequent `Drop` call.
    Quarantined,
}

/// Action required on the single transition out of [`TeardownState::Active`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::camera) enum TeardownAction {
    /// `GST_STATE_NULL` was confirmed; release quarantined DMA-BUF samples.
    DrainQuarantine,
    /// `GST_STATE_NULL` failed; keep quarantined DMA-BUF samples permanently retained.
    RetainQuarantine,
}

impl TeardownState {
    /// Transitions out of `Active` at most once by invoking `stop_fn`, which must return `true`
    /// only when the pipeline confirmed `GST_STATE_NULL`.
    ///
    /// Subsequent calls after entering `Stopped` or `Quarantined` are no-ops and never re-invoke
    /// `stop_fn` or return [`TeardownAction::DrainQuarantine`].
    pub(in crate::camera) fn finish(
        &mut self,
        stop_fn: impl FnOnce() -> bool,
    ) -> Option<TeardownAction> {
        if *self != Self::Active {
            return None;
        }
        if stop_fn() {
            *self = Self::Stopped;
            Some(TeardownAction::DrainQuarantine)
        } else {
            *self = Self::Quarantined;
            Some(TeardownAction::RetainQuarantine)
        }
    }
}

/// Selected GStreamer source element for Linux camera capture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::camera) enum LinuxSourceKind {
    V4l2(String),
    PipeWire,
}

/// Selects the GStreamer source element for Linux camera capture from the requested device ID, the
/// first discovered V4L2 capture node (when `requested_device_id` is `None`), and installed
/// GStreamer source factories.
pub(in crate::camera) fn select_linux_source_kind(
    requested_device_id: Option<&str>,
    first_v4l2_device: Option<&str>,
    has_v4l2: bool,
    has_pipewire: bool,
) -> Result<LinuxSourceKind, CameraError> {
    if let Some(id) = requested_device_id {
        if !validate_linux_device_path(id) {
            return Err(CameraError::DeviceNotFound(format!(
                "camera device '{id}' was not found"
            )));
        }
        if !has_v4l2 {
            return Err(CameraError::Unsupported(
                "GStreamer v4l2src plugin is unavailable".into(),
            ));
        }
        return Ok(LinuxSourceKind::V4l2(id.to_owned()));
    }
    if !has_v4l2 && !has_pipewire {
        return Err(CameraError::Unsupported(
            "neither v4l2src nor pipewiresrc GStreamer plugin is available".into(),
        ));
    }
    if let Some(path) = first_v4l2_device {
        if !has_v4l2 {
            return Err(CameraError::Unsupported(
                "GStreamer v4l2src plugin is unavailable".into(),
            ));
        }
        return Ok(LinuxSourceKind::V4l2(path.to_owned()));
    }
    if has_pipewire {
        return Ok(LinuxSourceKind::PipeWire);
    }
    Err(CameraError::DeviceNotFound(
        "no camera device is available".into(),
    ))
}

fn format_caps_suffix(width: Option<u32>, height: Option<u32>, fps: Option<u32>) -> String {
    let mut suffix = String::new();
    if let Some(w) = width {
        write!(suffix, ",width=(int){w}").ok();
    }
    if let Some(h) = height {
        write!(suffix, ",height=(int){h}").ok();
    }
    if let Some(f) = fps {
        write!(suffix, ",framerate=(fraction){f}/1").ok();
    }
    suffix
}

/// Builds a preference-ordered GStreamer `appsink` caps string from `base_caps` (semicolon-separated
/// format/memory structures) and optional requested `width`, `height`, and `fps`.
///
/// Emits exact `(width, height, fps)` first, then exact `(width, height)` without `framerate` when
/// `fps` was set, then up to two closest standard resolutions (ranked by Manhattan distance,
/// preferring larger-or-equal sizes on ties), and finally unconstrained `base_caps` so negotiation
/// falls back cleanly instead of failing on unsupported modes.
pub(in crate::camera) fn build_camera_appsink_caps(
    base_caps: &str,
    width: Option<u32>,
    height: Option<u32>,
    fps: Option<u32>,
) -> String {
    if width.is_none() && height.is_none() && fps.is_none() {
        return base_caps.to_owned();
    }
    let branches: Vec<&str> = base_caps
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if branches.is_empty() {
        return String::new();
    }

    let mut suffixes: Vec<String> = Vec::with_capacity(5);
    let mut push_unique = |s: String| {
        if !suffixes.contains(&s) {
            suffixes.push(s);
        }
    };

    push_unique(format_caps_suffix(width, height, fps));
    if fps.is_some() && (width.is_some() || height.is_some()) {
        push_unique(format_caps_suffix(width, height, None));
    }
    if width.is_some() || height.is_some() {
        let mut presets = STANDARD_SIZES;
        presets.sort_by_key(|&(pw, ph)| {
            let (dist, fits) = match (width, height) {
                (Some(rw), Some(rh)) => (
                    u64::from(pw.abs_diff(rw)) + u64::from(ph.abs_diff(rh)),
                    pw >= rw && ph >= rh,
                ),
                (Some(rw), None) => (u64::from(pw.abs_diff(rw)), pw >= rw),
                (None, Some(rh)) => (u64::from(ph.abs_diff(rh)), ph >= rh),
                (None, None) => (0, true),
            };
            (dist, !fits, pw)
        });
        let mut added = 0usize;
        for (pw, ph) in presets {
            if width == Some(pw) && height == Some(ph) {
                continue;
            }
            push_unique(format_caps_suffix(Some(pw), Some(ph), None));
            added += 1;
            if added == 2 {
                break;
            }
        }
    }
    push_unique(String::new());

    let mut out = String::new();
    for suffix in &suffixes {
        for branch in &branches {
            if !out.is_empty() {
                out.push_str("; ");
            }
            out.push_str(branch);
            out.push_str(suffix);
        }
    }
    out
}

/// Returns `true` when a GStreamer bus error indicates caps negotiation failed.
pub(in crate::camera) fn is_negotiation_error(message: &str) -> bool {
    crate::video::linux::state::is_gst_not_negotiated(message, None)
}

/// Maps a GStreamer bus error message to a structured [`CameraError`].
pub(in crate::camera) fn classify_gst_error(message: &str) -> CameraError {
    let trimmed = message.trim();
    let text = if trimmed.is_empty() {
        "GStreamer camera capture failed".to_owned()
    } else {
        trimmed.to_owned()
    };
    let lower = text.to_ascii_lowercase();
    if lower.contains("busy") || lower.contains("in use") || lower.contains("already open") {
        CameraError::Busy(text)
    } else if lower.contains("permission denied")
        || lower.contains("not permitted")
        || lower.contains("access denied")
        || lower.contains("unauthorized")
    {
        CameraError::PermissionDenied(text)
    } else if lower.contains("does not exist")
        || lower.contains("no such file")
        || lower.contains("no such device")
        || lower.contains("not found")
        || lower.contains("cannot identify device")
        || lower.contains("disconnected")
    {
        CameraError::DeviceNotFound(text)
    } else {
        CameraError::Backend(text)
    }
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
pub(super) mod imp {
    use super::{build_linux_camera_device, is_video_capture_caps, parse_video_node_index};
    use crate::camera::{CameraDevice, CameraError, MediaPermission};
    use core::mem::{offset_of, size_of};
    use std::fs::{self, OpenOptions};
    use std::io::{self, ErrorKind};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;

    pub(in crate::camera) const IS_SUPPORTED: bool = true;

    const SYSFS_V4L_DIR: &str = "/sys/class/video4linux";

    /// `struct v4l2_capability` from `<uapi/linux/videodev2.h>` (104 bytes on all Linux arches).
    #[repr(C)]
    #[derive(Default)]
    #[allow(dead_code)]
    struct V4l2Capability {
        driver: [u8; 16],
        card: [u8; 32],
        bus_info: [u8; 32],
        version: u32,
        capabilities: u32,
        device_caps: u32,
        reserved: [u32; 3],
    }

    const _: () = {
        assert!(size_of::<V4l2Capability>() == 104);
        assert!(offset_of!(V4l2Capability, capabilities) == 84);
        assert!(offset_of!(V4l2Capability, device_caps) == 88);
    };

    /// `_IOR('V', 0, struct v4l2_capability)` from `<uapi/linux/videodev2.h>`.
    #[cfg(any(
        target_arch = "powerpc",
        target_arch = "powerpc64",
        target_arch = "mips",
        target_arch = "mips64",
        target_arch = "sparc",
        target_arch = "sparc64"
    ))]
    const VIDIOC_QUERYCAP_RAW: u32 = 0x4068_5600;
    /// `_IOR('V', 0, struct v4l2_capability)` from `<uapi/linux/videodev2.h>` (`asm-generic`).
    #[cfg(not(any(
        target_arch = "powerpc",
        target_arch = "powerpc64",
        target_arch = "mips",
        target_arch = "mips64",
        target_arch = "sparc",
        target_arch = "sparc64"
    )))]
    const VIDIOC_QUERYCAP_RAW: u32 = 0x8068_5600;

    #[allow(clippy::cast_possible_wrap, clippy::unnecessary_cast)]
    const VIDIOC_QUERYCAP: libc::Ioctl = VIDIOC_QUERYCAP_RAW as libc::Ioctl;

    fn query_cap(dev_path: &str) -> io::Result<V4l2Capability> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(dev_path)?;
        let mut cap = V4l2Capability::default();
        loop {
            // SAFETY: `file` holds a live descriptor and `&raw mut cap` points to a 104-byte
            // writable `V4l2Capability` matching `VIDIOC_QUERYCAP`.
            let ret = unsafe { libc::ioctl(file.as_raw_fd(), VIDIOC_QUERYCAP, &raw mut cap) };
            if ret == 0 {
                return Ok(cap);
            }
            let err = io::Error::last_os_error();
            if err.kind() != ErrorKind::Interrupted {
                return Err(err);
            }
        }
    }

    /// Verifies that `dev_path` opens as a V4L2 single-planar video capture node (rejecting
    /// missing paths and metadata-only companion nodes).
    pub(super) fn verify_v4l2_capture_device(dev_path: &str) -> Result<(), CameraError> {
        let cap = query_cap(dev_path).map_err(|err| {
            if err.kind() == ErrorKind::PermissionDenied {
                CameraError::PermissionDenied(format!(
                    "permission denied opening camera device '{dev_path}'"
                ))
            } else {
                CameraError::DeviceNotFound(format!("camera device '{dev_path}' was not found"))
            }
        })?;
        if !is_video_capture_caps(cap.capabilities, cap.device_caps) {
            return Err(CameraError::DeviceNotFound(format!(
                "camera device '{dev_path}' does not support video capture"
            )));
        }
        Ok(())
    }

    pub(in crate::camera) fn permission() -> MediaPermission {
        MediaPermission::Granted
    }

    pub(in crate::camera) fn request_permission(callback: Box<dyn FnOnce(MediaPermission) + Send>) {
        callback(MediaPermission::Granted);
    }

    pub(in crate::camera) fn list_devices() -> Vec<CameraDevice> {
        let Ok(entries) = fs::read_dir(SYSFS_V4L_DIR) else {
            return Vec::new();
        };
        let mut nodes = Vec::new();
        for entry in entries.flatten() {
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if let Some(index) = parse_video_node_index(&name) {
                nodes.push((index, name, entry.path()));
            }
        }
        nodes.sort_unstable_by_key(|(index, _, _)| *index);

        let mut devices = Vec::with_capacity(nodes.len());
        for (_, name, sysfs_path) in nodes {
            if !sysfs_path.join("device").exists() {
                continue;
            }
            let sysfs_name = fs::read_to_string(sysfs_path.join("name")).ok();
            let dev_path = format!("/dev/{name}");
            let Ok(cap) = query_cap(&dev_path) else {
                continue;
            };
            if let Some(dev) = build_linux_camera_device(
                &name,
                sysfs_name.as_deref(),
                &cap.card,
                cap.capabilities,
                cap.device_caps,
                devices.is_empty(),
            ) {
                devices.push(dev);
            }
        }
        devices
    }
}

#[cfg(target_os = "linux")]
pub(in crate::camera) use imp::{IS_SUPPORTED, list_devices, permission, request_permission};
#[cfg(target_os = "linux")]
pub(in crate::camera) use stream::{LinuxSession, start};
