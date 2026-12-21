//! Build script for `rune-update`.
//!
//! Strictly a zero-op unless targeting Windows with `feature = "test-hooks"`. When both are set:
//! 1. Emits minimal Win32 `RT_VERSION` (`VS_VERSION_INFO`) `.res` files (zero `rc.exe` /
//!    `winresource` dependency):
//!    - `rune_update_thin_probe.res` with frozen `ProductVersion = "1.1.0"` linked into
//!      `rune-update-thin-probe.exe`.
//!    - `probe_shim_dll.res` with a fixed-width 32-UTF-16-unit `ProductVersion` slot
//!      (`"0.0.1-probe-dll"`) linked into `probe_shim_dll.dll`.
//! 2. Compiles the 40-line `probe_shim_dll.rs` (`cdylib`, `< 0.3 s`) into `$OUT_DIR/probe_shim_dll.dll`
//!    and exports its path via `RUNE_UPDATE_PROBE_SHIM_DLL`.

#![forbid(unsafe_code)]

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

const PROBE_SHIM_DLL_SRC: &str = r#"
use std::sync::atomic::{AtomicU8, Ordering};

const SLOT_LEN: usize = 256;
const MAGIC: &[u8; 8] = b"RNUPRBE1";

#[repr(C, align(8))]
struct ProbeStampSlot {
    bytes: [AtomicU8; SLOT_LEN],
}

const fn copy_slice(dst: &mut [u8; SLOT_LEN], off: usize, src: &[u8]) {
    let mut i = 0;
    while i < src.len() {
        dst[off + i] = src[i];
        i += 1;
    }
}

const fn default_slot() -> ProbeStampSlot {
    let mut raw = [0u8; SLOT_LEN];
    copy_slice(&mut raw, 0, MAGIC);
    copy_slice(&mut raw, 8, b"rune-thin-probe");
    copy_slice(&mut raw, 40, b"0.0.1-probe-dll");
    copy_slice(&mut raw, 104, b"dev");
    copy_slice(&mut raw, 136, b"happy");
    let mut out = [const { AtomicU8::new(0) }; SLOT_LEN];
    let mut i = 0;
    while i < SLOT_LEN {
        out[i] = AtomicU8::new(raw[i]);
        i += 1;
    }
    ProbeStampSlot { bytes: out }
}

#[used]
static STAMP: ProbeStampSlot = default_slot();

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rune_thin_probe_read_stamp(out: *mut u8, cap: usize) -> usize {
    if out.is_null() || cap < SLOT_LEN {
        return 0;
    }
    for i in 0..SLOT_LEN {
        let b = STAMP.bytes[i].load(Ordering::Acquire);
        // SAFETY: caller guarantees `out` points to at least `SLOT_LEN` writable bytes.
        unsafe { *out.add(i) = b };
    }
    SLOT_LEN
}
"#;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    let is_windows =
        std::env::var_os("CARGO_CFG_TARGET_OS").as_deref() == Some(std::ffi::OsStr::new("windows"));
    let has_test_hooks = std::env::var_os("CARGO_FEATURE_TEST_HOOKS").is_some();
    if !is_windows || !has_test_hooks {
        return;
    }

    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR must be set"));
    println!("cargo:rerun-if-env-changed=RUSTC");
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| OsString::from("rustc"));
    let target = std::env::var_os("TARGET").expect("TARGET must be set");

    let exe_res = out_dir.join("rune_update_thin_probe.res");
    let dll_res = out_dir.join("probe_shim_dll.res");
    write_version_res(&exe_res, "1.1.0", 16, 1, (1, 1, 0, 0));
    write_version_res(&dll_res, "0.0.1-probe-dll", 32, 2, (0, 0, 1, 0));

    let shim_src = out_dir.join("probe_shim_dll.rs");
    std::fs::write(&shim_src, PROBE_SHIM_DLL_SRC).expect("write probe_shim_dll.rs");

    let shim_dll = out_dir.join("probe_shim_dll.dll");
    let mut link_arg = OsString::from("link-arg=");
    link_arg.push(dll_res.as_os_str());

    let status = Command::new(&rustc)
        .arg("--crate-name")
        .arg("probe_shim_dll")
        .arg("--crate-type")
        .arg("cdylib")
        .arg("--edition")
        .arg("2024")
        .arg("--target")
        .arg(&target)
        // Keep at opt-level=0 (opt-level=1 is banned on aarch64 under rustc 1.99.1).
        .arg("-C")
        .arg("opt-level=0")
        .arg("-C")
        .arg(&link_arg)
        .arg(&shim_src)
        .arg("-o")
        .arg(&shim_dll)
        .status()
        .expect("invoke rustc to compile probe_shim_dll");
    assert!(
        status.success(),
        "compiling probe_shim_dll.dll failed with status {status}"
    );

    println!(
        "cargo:rustc-env=RUNE_UPDATE_PROBE_SHIM_DLL={}",
        shim_dll.display()
    );
    println!(
        "cargo:rustc-link-arg-bin=rune-update-thin-probe={}",
        exe_res.display()
    );
}

fn align4(buf: &mut Vec<u8>) {
    while buf.len() % 4 != 0 {
        buf.push(0);
    }
}

fn push_u16(buf: &mut Vec<u8>, v: u16) {
    buf.extend_from_slice(&v.to_le_bytes());
}

fn push_u32(buf: &mut Vec<u8>, v: u32) {
    buf.extend_from_slice(&v.to_le_bytes());
}

fn push_utf16_nul(buf: &mut Vec<u8>, s: &str) {
    for u in s.encode_utf16() {
        push_u16(buf, u);
    }
    push_u16(buf, 0);
}

fn build_string_entry(key: &str, value: &str, slot_units: usize) -> Vec<u8> {
    let mut units: Vec<u16> = value.encode_utf16().collect();
    assert!(
        units.len() < slot_units,
        "version string '{value}' exceeds slot_units {slot_units}"
    );
    units.resize(slot_units, 0);

    let mut out = Vec::new();
    push_u16(&mut out, 0); // wLength placeholder
    push_u16(&mut out, slot_units as u16); // wValueLength in WCHARs
    push_u16(&mut out, 1); // wType = text
    push_utf16_nul(&mut out, key);
    align4(&mut out);
    for u in units {
        push_u16(&mut out, u);
    }
    let len = out.len() as u16;
    out[0..2].copy_from_slice(&len.to_le_bytes());
    out
}

fn build_node(
    key: &str,
    w_type: u16,
    value_len: u16,
    value: &[u8],
    children: &[Vec<u8>],
) -> Vec<u8> {
    let mut out = Vec::new();
    push_u16(&mut out, 0); // wLength placeholder
    push_u16(&mut out, value_len);
    push_u16(&mut out, w_type);
    push_utf16_nul(&mut out, key);
    align4(&mut out);
    out.extend_from_slice(value);
    for (idx, child) in children.iter().enumerate() {
        if idx > 0 || !value.is_empty() {
            align4(&mut out);
        }
        out.extend_from_slice(child);
    }
    let len = out.len() as u16;
    out[0..2].copy_from_slice(&len.to_le_bytes());
    out
}

fn write_version_res(
    path: &Path,
    version: &str,
    slot_units: usize,
    file_type: u32,
    fixed: (u16, u16, u16, u16),
) {
    let prod_ver = build_string_entry("ProductVersion", version, slot_units);
    let file_ver = build_string_entry("FileVersion", version, slot_units);
    let string_table = build_node("040904b0", 1, 0, &[], &[prod_ver, file_ver]);
    let string_file_info = build_node("StringFileInfo", 1, 0, &[], &[string_table]);

    let translation_val = [0x09u8, 0x04, 0xB0, 0x04];
    let translation = build_node("Translation", 0, 4, &translation_val, &[]);
    let var_file_info = build_node("VarFileInfo", 1, 0, &[], &[translation]);

    let ver_ms = (u32::from(fixed.0) << 16) | u32::from(fixed.1);
    let ver_ls = (u32::from(fixed.2) << 16) | u32::from(fixed.3);
    let mut ffi = Vec::with_capacity(52);
    for word in [
        0xFEEF_04BDu32, // dwSignature
        0x0001_0000,    // dwStrucVersion
        ver_ms,         // dwFileVersionMS
        ver_ls,         // dwFileVersionLS
        ver_ms,         // dwProductVersionMS
        ver_ls,         // dwProductVersionLS
        0x0000_003F,    // dwFileFlagsMask
        0,              // dwFileFlags
        0x0004_0004,    // dwFileOS (VOS_NT_WINDOWS32)
        file_type,      // dwFileType (1 = VFT_APP, 2 = VFT_DLL)
        0,              // dwFileSubtype
        0,              // dwFileDateMS
        0,              // dwFileDateLS
    ] {
        push_u32(&mut ffi, word);
    }

    let root = build_node(
        "VS_VERSION_INFO",
        0,
        ffi.len() as u16,
        &ffi,
        &[string_file_info, var_file_info],
    );

    let mut res = Vec::with_capacity(64 + root.len() + 4);
    // 32-byte empty .res header
    push_u32(&mut res, 0);
    push_u32(&mut res, 32);
    push_u16(&mut res, 0xFFFF);
    push_u16(&mut res, 0);
    push_u16(&mut res, 0xFFFF);
    push_u16(&mut res, 0);
    push_u32(&mut res, 0);
    push_u16(&mut res, 0);
    push_u16(&mut res, 0);
    push_u32(&mut res, 0);
    push_u32(&mut res, 0);

    // 32-byte RT_VERSION (16) / ID 1 entry header
    push_u32(&mut res, root.len() as u32);
    push_u32(&mut res, 32);
    push_u16(&mut res, 0xFFFF);
    push_u16(&mut res, 16);
    push_u16(&mut res, 0xFFFF);
    push_u16(&mut res, 1);
    push_u32(&mut res, 0);
    push_u16(&mut res, 0x0030);
    push_u16(&mut res, 0x0409);
    push_u32(&mut res, 0);
    push_u32(&mut res, 0);
    res.extend_from_slice(&root);
    align4(&mut res);

    std::fs::write(path, res).expect("write Win32 .res file");
}
