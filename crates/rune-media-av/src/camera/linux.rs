//! Linux camera permission and device enumeration via `/sys/class/video4linux` and V4L2
//! `VIDIOC_QUERYCAP`.
//!
//! Checks `V4L2_CAP_DEVICE_CAPS` so per-node `device_caps` are inspected on modern kernels,
//! skipping metadata-only companion nodes (such as `/dev/video1` on UVC webcams).

use super::{CameraDevice, CameraPosition, clean_device_string};

/// `V4L2_CAP_VIDEO_CAPTURE` from `<linux/videodev2.h>`.
pub(super) const V4L2_CAP_VIDEO_CAPTURE: u32 = 0x0000_0001;
/// `V4L2_CAP_META_CAPTURE` from `<linux/videodev2.h>`.
#[cfg(test)]
pub(super) const V4L2_CAP_META_CAPTURE: u32 = 0x0080_0000;
/// `V4L2_CAP_DEVICE_CAPS` from `<linux/videodev2.h>`.
pub(super) const V4L2_CAP_DEVICE_CAPS: u32 = 0x8000_0000;

/// Returns the capability bitmask that applies to this specific `/dev/videoN` node.
pub(super) const fn effective_v4l2_caps(capabilities: u32, device_caps: u32) -> u32 {
    if (capabilities & V4L2_CAP_DEVICE_CAPS) != 0 {
        device_caps
    } else {
        capabilities
    }
}

/// Returns `true` when the queried V4L2 node supports single-planar video capture.
pub(super) const fn is_video_capture_caps(capabilities: u32, device_caps: u32) -> bool {
    (effective_v4l2_caps(capabilities, device_caps) & V4L2_CAP_VIDEO_CAPTURE) != 0
}

/// Parses the numeric suffix of a `/sys/class/video4linux/video<N>` entry name.
pub(super) fn parse_video_node_index(entry_name: &str) -> Option<u32> {
    let suffix = entry_name.strip_prefix("video")?;
    if suffix.is_empty() || !suffix.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    suffix.parse::<u32>().ok()
}

/// Cleans the contents of `/sys/class/video4linux/video<N>/name`.
pub(super) fn parse_sysfs_name(raw: &str) -> Option<String> {
    let cleaned = clean_device_string(raw);
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

/// Decodes a fixed-size NUL-terminated V4L2 string buffer (such as `v4l2_capability.card`).
pub(super) fn parse_cstr_bytes(bytes: &[u8]) -> Option<String> {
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
pub(super) fn build_linux_camera_device(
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
    Some(CameraDevice::new(id, name, is_default, CameraPosition::Unknown))
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
mod imp {
    use super::{build_linux_camera_device, parse_video_node_index};
    use crate::camera::{CameraDevice, MediaPermission};
    use core::mem::{offset_of, size_of};
    use std::fs::{self, OpenOptions};
    use std::io::ErrorKind;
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

    fn query_cap(dev_path: &str) -> Option<V4l2Capability> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(dev_path)
            .ok()?;
        let mut cap = V4l2Capability::default();
        loop {
            // SAFETY: `file` holds a live descriptor and `&raw mut cap` points to a 104-byte
            // writable `V4l2Capability` matching `VIDIOC_QUERYCAP`.
            let ret = unsafe { libc::ioctl(file.as_raw_fd(), VIDIOC_QUERYCAP, &raw mut cap) };
            if ret == 0 {
                return Some(cap);
            }
            if std::io::Error::last_os_error().kind() != ErrorKind::Interrupted {
                return None;
            }
        }
    }

    pub(in crate::camera) fn permission() -> MediaPermission {
        MediaPermission::Granted
    }

    pub(in crate::camera) fn request_permission(
        callback: Box<dyn FnOnce(MediaPermission) + Send>,
    ) {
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
            let Some(cap) = query_cap(&dev_path) else {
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
pub(super) use imp::{IS_SUPPORTED, list_devices, permission, request_permission};
