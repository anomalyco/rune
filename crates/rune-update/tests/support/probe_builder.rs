//! Self-stamping helper that copies `rune-update-probe` and patches its 256-byte `ProbeStampSlot`
//! (`MAGIC = b"RNUPRBE1"`) in memory.

#![forbid(unsafe_code)]
#![allow(dead_code)]

use std::io;
use std::path::{Path, PathBuf};

pub const PROBE_STAMP_LEN: usize = 256;
pub const PROBE_MAGIC: &[u8; 8] = b"RNUPRBE1";

/// Parameters stamped into a copied `rune-update-probe` binary.
#[derive(Clone, Debug)]
pub struct ProbeSpec<'a> {
    pub app: &'a str,
    pub version: &'a str,
    pub channel: &'a str,
    pub mode: &'a str,
    pub extra_u64: u64,
}

impl<'a> Default for ProbeSpec<'a> {
    fn default() -> Self {
        Self {
            app: "rune-probe",
            version: "1.0.0",
            channel: "dev",
            mode: "happy",
            extra_u64: 0,
        }
    }
}

/// Copies `source_bin` to `dest_bin`, locates the unique `RNUPRBE1` 256-byte slot, patches
/// `app`, `version`, `channel`, `mode`, and `extra_u64`, and preserves executable permissions.
pub fn stamp_probe_binary(
    source_bin: &Path,
    dest_bin: &Path,
    spec: &ProbeSpec<'_>,
) -> io::Result<PathBuf> {
    let mut bytes = std::fs::read(source_bin)?;
    patch_stamp_in_place(&mut bytes, spec)?;
    if let Some(parent) = dest_bin.parent() {
        std::fs::create_dir_all(parent)?;
    }
    static NEXT_TMP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = NEXT_TMP.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let file_name = dest_bin.file_name().and_then(|n| n.to_str()).unwrap_or("probe");
    let tmp_bin = dest_bin.with_file_name(format!(".{file_name}.tmp-{}-{seq}", std::process::id()));
    let publish = (|| -> io::Result<()> {
        std::fs::write(&tmp_bin, &bytes)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mut perms = std::fs::metadata(&tmp_bin)?.permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&tmp_bin, perms)?;
        }
        std::fs::rename(&tmp_bin, dest_bin)
    })();
    if let Err(err) = publish {
        std::fs::remove_file(&tmp_bin).ok();
        return Err(err);
    }
    #[cfg(target_os = "macos")]
    {
        let status = std::process::Command::new("/usr/bin/codesign")
            .args(["--force", "--sign", "-"])
            .arg(dest_bin)
            .status()?;
        if !status.success() {
            return Err(io::Error::other(format!(
                "codesign ad-hoc re-sign failed for {} with status {status}",
                dest_bin.display()
            )));
        }
    }
    Ok(dest_bin.to_path_buf())
}

/// Patches the 256-byte `ProbeStampSlot` inside `image` in place.
pub fn patch_stamp_in_place(image: &mut [u8], spec: &ProbeSpec<'_>) -> io::Result<()> {
    let pos = find_magic(image).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "ProbeStampSlot magic RNUPRBE1 not found in probe binary",
        )
    })?;
    if pos + PROBE_STAMP_LEN > image.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "ProbeStampSlot extends past end of binary",
        ));
    }
    let slot = &mut image[pos..pos + PROBE_STAMP_LEN];
    slot[8..256].fill(0);
    write_field(&mut slot[8..40], spec.app)?;
    write_field(&mut slot[40..104], spec.version)?;
    write_field(&mut slot[104..136], spec.channel)?;
    write_field(&mut slot[136..232], spec.mode)?;
    slot[232..240].copy_from_slice(&spec.extra_u64.to_le_bytes());
    Ok(())
}

fn find_magic(haystack: &[u8]) -> Option<usize> {
    haystack
        .windows(PROBE_MAGIC.len())
        .position(|w| w == PROBE_MAGIC)
}

fn write_field(dst: &mut [u8], value: &str) -> io::Result<()> {
    let bytes = value.as_bytes();
    if bytes.len() >= dst.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("stamp field too long ({} >= {})", bytes.len(), dst.len()),
        ));
    }
    dst[..bytes.len()].copy_from_slice(bytes);
    dst[bytes.len()] = 0;
    Ok(())
}
