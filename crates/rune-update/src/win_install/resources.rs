//! Build-script helpers for embedding Windows icons, version info (`VS_VERSION_INFO`), and
//! application manifests into executables and companion libraries in pure Rust.
//!
//! Emits a deterministic 32-bit Win32 `.res` binary directly (`RT_ICON`, `RT_GROUP_ICON`,
//! `RT_VERSION`, and optional `RT_MANIFEST`). MSVC targets (`link.exe` and `lld-link`) consume
//! `main_res.res` directly via `cargo:rustc-link-arg`; GNU targets convert it to `main_res.o` via
//! `windres -J res -O coff` (emitting `cargo:rerun-if-env-changed` for `WINDRES` and
//! `CROSS_COMPILE`, and skipping `windres` when `main_res.res`, the resolved tool stamp, and a
//! non-empty `main_res.o` are unchanged).

#![forbid(unsafe_code)]

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{fs, io};

const RES_HEADER_SIZE: u32 = 32;
const ORDINAL_MARKER: u16 = 0xFFFF;
const DEFAULT_ID: u16 = 1;
const ICON_TYPE: u16 = 1;
const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
const RT_VERSION: u16 = 16;
const RT_MANIFEST: u16 = 24;
// Win32 resource memory flags (MOVEABLE = 0x0010, PURE = 0x0020, DISCARDABLE = 0x1000).
const MEM_ICON: u16 = 0x1010;
const MEM_GROUP_ICON: u16 = 0x1030;
const MEM_FIXED_DATA: u16 = 0x0030;
// Language-neutral (0x0000) + Unicode UTF-16LE (code page 0x04B0) for locale-independent output.
const LANG_NEUTRAL: u16 = 0x0000;
const TRANSLATION: [u8; 4] = [0x00, 0x00, 0xB0, 0x04];
const VS_FFI_SIGNATURE: u32 = 0xFEEF_04BD;
const VFT_APP: u32 = 1;
const VFT_DLL: u32 = 2;
const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

/// Resources embedded into a Windows executable during `build.rs`.
pub struct Resources<'a> {
    icon: &'a Path,
    manifest: &'a Path,
    description: &'a str,
    product: &'a str,
    publisher: &'a str,
    file_name: &'a str,
    version: &'a str,
}

impl<'a> Resources<'a> {
    pub fn new(icon: &'a Path, manifest: &'a Path, file_name: &'a str, version: &'a str) -> Self {
        Self {
            icon,
            manifest,
            description: "",
            product: "",
            publisher: "",
            file_name,
            version,
        }
    }

    /// Sets `FileDescription`, `ProductName`, and `CompanyName`.
    pub fn names(mut self, description: &'a str, product: &'a str, publisher: &'a str) -> Self {
        self.description = description;
        self.product = product;
        self.publisher = publisher;
        self
    }
}

/// Compiles icon, manifest, and version resources into the executable being built.
pub fn embed(r: &Resources<'_>) -> Result<(), String> {
    println!("cargo:rerun-if-changed={}", r.icon.display());
    println!("cargo:rerun-if-changed={}", r.manifest.display());
    embed_inner(r, true, VFT_APP).map_err(|e| format!("windows resources: {e}"))
}

/// Compiles icon and version info into a companion library (`.dll`); Windows reads the
/// application manifest from the hosting `.exe`.
pub fn embed_library(
    icon: &Path,
    file_name: &str,
    version_text: &str,
    description: &str,
    product: &str,
    publisher: &str,
) -> Result<(), String> {
    println!("cargo:rerun-if-changed={}", icon.display());
    let r = Resources::new(icon, Path::new(""), file_name, version_text).names(
        description,
        product,
        publisher,
    );
    embed_inner(&r, false, VFT_DLL).map_err(|e| format!("windows resources: {e}"))
}

/// Packs `major.minor.patch[-preN]` into a 64-bit `VS_FIXEDFILEINFO` version word.
pub fn pack(version: &str) -> u64 {
    let (core, pre) = version.split_once('-').unwrap_or((version, ""));
    let mut parts = core.split('.').map(|p| p.parse::<u16>().unwrap_or(0));
    let mut next = || u64::from(parts.next().unwrap_or(0));
    let (major, minor, patch) = (next(), next(), next());
    let trim_len = pre
        .as_bytes()
        .iter()
        .rev()
        .take_while(|b| b.is_ascii_digit())
        .count();
    let build = u64::from(pre[pre.len() - trim_len..].parse::<u16>().unwrap_or(0));
    (major << 48) | (minor << 32) | (patch << 16) | build
}

fn env_os(name: &str) -> Option<OsString> {
    std::env::var_os(name).filter(|v| !v.is_empty())
}

fn env_str(name: &str) -> Option<String> {
    env_os(name).and_then(|v| v.into_string().ok())
}

fn rerun_env_directives(target_env: &str) -> &'static [&'static str] {
    if target_env == "gnu" {
        &[
            "cargo:rerun-if-env-changed=WINDRES",
            "cargo:rerun-if-env-changed=CROSS_COMPILE",
        ]
    } else {
        &[]
    }
}

fn embed_inner(r: &Resources<'_>, with_manifest: bool, file_type: u32) -> Result<(), String> {
    let out_dir = PathBuf::from(env_os("OUT_DIR").ok_or("OUT_DIR is not set")?);
    let env = env_str("CARGO_CFG_TARGET_ENV").ok_or("CARGO_CFG_TARGET_ENV is not set")?;
    let pkg = env_os("CARGO_MANIFEST_DIR").map(PathBuf::from);
    for line in rerun_env_directives(&env) {
        println!("{line}");
    }
    let (arch, wr) = if env == "gnu" {
        (
            env_str("CARGO_CFG_TARGET_ARCH"),
            resolve_windres(
                env_os("WINDRES").as_deref(),
                env_os("CROSS_COMPILE").as_deref(),
                env_str("HOST").as_deref(),
                env_str("TARGET").as_deref(),
                cfg!(all(windows, target_env = "msvc")),
            ),
        )
    } else {
        (None, OsString::new())
    };
    let dirs = emit_for_target(
        r,
        with_manifest,
        file_type,
        &out_dir,
        pkg.as_deref(),
        &env,
        arch.as_deref(),
        &wr,
    )?;
    for line in dirs {
        println!("{line}");
    }
    Ok(())
}

fn emit_for_target(
    r: &Resources<'_>,
    with_manifest: bool,
    file_type: u32,
    out_dir: &Path,
    manifest_dir: Option<&Path>,
    target_env: &str,
    target_arch: Option<&str>,
    windres: &OsStr,
) -> Result<Vec<String>, String> {
    if !matches!(target_env, "msvc" | "gnu") {
        return Err(format!("unsupported CARGO_CFG_TARGET_ENV {target_env:?}"));
    }
    let icon_bytes = read_input(r.icon, manifest_dir, "icon")?;
    let manifest_bytes = with_manifest
        .then(|| read_input(r.manifest, manifest_dir, "manifest"))
        .transpose()?;
    let res_bytes = build_res_bytes(&icon_bytes, manifest_bytes.as_deref(), r, file_type)?;
    let res_path = out_dir.join("main_res.res");
    let res_changed = !fs::read(&res_path).is_ok_and(|cur| cur == res_bytes);
    if target_env == "msvc" {
        if res_changed {
            write_file(&res_path, &res_bytes)?;
        }
        return Ok(vec![format!("cargo:rustc-link-arg={}", res_path.display())]);
    }
    let obj_path = out_dir.join("main_res.o");
    let stamp_path = out_dir.join("main_res.o.stamp");
    if res_changed {
        // Clear the stamp before updating `main_res.res` so an interrupted or failed `windres`
        // run cannot leave an older `main_res.o` paired with a matching stamp on retry.
        remove_if_exists(&stamp_path)?;
        write_file(&res_path, &res_bytes)?;
    }
    let target_args = windres_target_args(windres, target_arch);
    let stamp = windres_stamp(windres, target_args);
    let obj_fresh = !res_changed
        && obj_path.metadata().is_ok_and(|m| m.is_file() && m.len() > 0)
        && fs::read(&stamp_path).is_ok_and(|cur| cur == stamp);
    if !obj_fresh {
        if !res_changed {
            remove_if_exists(&stamp_path)?;
        }
        compile_res_to_coff_gnu(&res_path, &obj_path, windres, target_args)?;
        write_file(&stamp_path, &stamp)?;
    }
    Ok(vec![
        format!("cargo:rustc-link-search=native={}", out_dir.display()),
        format!("cargo:rustc-link-arg={}", obj_path.display()),
    ])
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    fs::write(path, bytes).map_err(|e| format!("write `{}`: {e}", path.display()))
}

fn remove_if_exists(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("remove `{}`: {e}", path.display())),
    }
}

fn windres_stamp(windres: &OsStr, target_args: &[&str]) -> Vec<u8> {
    let tool = windres.as_encoded_bytes();
    let mut stamp = Vec::with_capacity(tool.len() + 32);
    stamp.extend_from_slice(tool);
    for arg in target_args {
        stamp.push(0);
        stamp.extend_from_slice(arg.as_bytes());
    }
    stamp
}

fn read_input(path: &Path, manifest_dir: Option<&Path>, label: &str) -> Result<Vec<u8>, String> {
    let err = match fs::read(path) {
        Ok(bytes) => return Ok(bytes),
        Err(err) => err,
    };
    if err.kind() == io::ErrorKind::NotFound && path.is_relative() {
        if let Some(dir) = manifest_dir {
            let joined = dir.join(path);
            return fs::read(&joined)
                .map_err(|e| format!("read {label} `{}`: {e}", joined.display()));
        }
    }
    Err(format!("read {label} `{}`: {err}", path.display()))
}

fn compile_res_to_coff_gnu(
    res: &Path,
    obj: &Path,
    windres: &OsStr,
    target_args: &[&str],
) -> Result<(), String> {
    let tool = windres.to_string_lossy();
    let out = Command::new(windres)
        .args(["-J", "res", "-O", "coff"])
        .args(target_args)
        .arg("-i")
        .arg(res)
        .arg("-o")
        .arg(obj)
        .output()
        .map_err(|e| format!("invoke `{tool}`: {e}"))?;
    if !out.status.success() {
        let use_out = out.stderr.trim_ascii().is_empty();
        let raw = if use_out { &out.stdout } else { &out.stderr };
        let msg = String::from_utf8_lossy(raw);
        let msg = msg.trim();
        let status = out.status;
        return Err(format!("`{tool}` failed ({status}): {msg}"));
    }
    Ok(())
}

fn resolve_windres(
    windres_env: Option<&OsStr>,
    cross_compile: Option<&OsStr>,
    host: Option<&str>,
    target: Option<&str>,
    is_msvc_host: bool,
) -> OsString {
    if let Some(path) = windres_env {
        return path.to_os_string();
    }
    if let Some(prefix) = cross_compile {
        let mut path = prefix.to_os_string();
        path.push("windres");
        return path;
    }
    if is_msvc_host || !matches!((host, target), (Some(h), Some(t)) if h != t) {
        return OsString::from("windres");
    }
    let prefix = match target {
        Some("x86_64-pc-windows-gnu" | "x86_64-pc-windows-msvc") => "x86_64-w64-mingw32-",
        Some("i686-pc-windows-gnu" | "i686-pc-windows-msvc") => "i686-w64-mingw32-",
        Some("i586-pc-windows-gnu" | "i586-pc-windows-msvc") => "i586-w64-mingw32-",
        Some(
            "aarch64-pc-windows-gnu"
            | "x86_64-pc-windows-gnullvm"
            | "i686-pc-windows-gnullvm"
            | "aarch64-pc-windows-gnullvm",
        ) => "llvm-",
        _ => "",
    };
    OsString::from(format!("{prefix}windres"))
}

fn is_llvm_windres(windres: &OsStr) -> bool {
    let Some(stem) = Path::new(windres).file_stem().and_then(OsStr::to_str) else {
        return false;
    };
    stem.eq_ignore_ascii_case("llvm-windres")
        || stem
            .get(..13)
            .is_some_and(|p| p.eq_ignore_ascii_case("llvm-windres-"))
}

fn windres_target_args(windres: &OsStr, target_arch: Option<&str>) -> &'static [&'static str] {
    match target_arch {
        Some("x86_64") => &["--target", "pe-x86-64"],
        Some("x86") => &["--target", "pe-i386"],
        // `llvm-windres` rejects `pe-aarch64-little` and defaults to the host arch unprefixed.
        Some("aarch64") if is_llvm_windres(windres) => &["--target", "aarch64-w64-mingw32"],
        _ => &[],
    }
}

fn build_res_bytes(
    icon_bytes: &[u8],
    manifest_bytes: Option<&[u8]>,
    r: &Resources<'_>,
    file_type: u32,
) -> Result<Vec<u8>, String> {
    let ver = build_version_info(r, file_type)?;
    let m_len = manifest_bytes.map_or(0, <[u8]>::len);
    let mut out = Vec::with_capacity(icon_bytes.len() + m_len + ver.len() + 256);
    // 32-byte empty header required at the start of every 32-bit Win32 `.res` file.
    write_res_header(&mut out, 0, 0, 0, 0);
    write_ico_resources(&mut out, icon_bytes)?;
    write_res_entry(&mut out, RT_VERSION, DEFAULT_ID, MEM_FIXED_DATA, &ver)?;
    if let Some(manifest) = manifest_bytes {
        write_res_entry(&mut out, RT_MANIFEST, DEFAULT_ID, MEM_FIXED_DATA, manifest)?;
    }
    Ok(out)
}

fn write_ico_resources(out: &mut Vec<u8>, bytes: &[u8]) -> Result<(), String> {
    let trunc = || "invalid .ico: truncated header".to_owned();
    let reserved = u16_le(bytes, 0).ok_or_else(trunc)?;
    let kind = u16_le(bytes, 2).ok_or_else(trunc)?;
    let count = u16_le(bytes, 4).ok_or_else(trunc)?;
    if reserved != 0 || kind != ICON_TYPE {
        return Err(format!("invalid .ico: bad header ({reserved}, {kind})"));
    }
    if count == 0 {
        return Err("invalid .ico: contains no icon images".to_owned());
    }
    let n = usize::from(count);
    let Some(dir_end) = n
        .checked_mul(16)
        .and_then(|v| v.checked_add(6))
        .filter(|&e| e <= bytes.len())
    else {
        return Err("invalid .ico: directory exceeds file length".to_owned());
    };
    let max_payload = bytes.len() - dir_end;
    let (mut spans, mut total) = (Vec::with_capacity(n), 0usize);
    for idx in 0..n {
        let off = 6 + idx * 16;
        let data_len = u32_le(bytes, off + 8).unwrap_or(0);
        let img_off = u32_le(bytes, off + 12).unwrap_or(0);
        if data_len == 0 {
            return Err(format!("invalid .ico: entry {idx} has zero length"));
        }
        let Some((s, e)) = usize::try_from(img_off)
            .ok()
            .zip(usize::try_from(data_len).ok())
            .and_then(|(s, l)| s.checked_add(l).map(|e| (s, e)))
            .filter(|&(s, e)| s >= dir_end && e <= bytes.len())
        else {
            return Err(format!("invalid .ico: entry {idx} out of bounds"));
        };
        total = total
            .checked_add(e - s)
            .filter(|&t| t <= max_payload)
            .ok_or("invalid .ico: overlapping icon entries")?;
        spans.push((s, e, data_len));
    }
    let mut sorted = spans.clone();
    sorted.sort_unstable();
    if sorted.windows(2).any(|w| w[0].1 > w[1].0) {
        return Err("invalid .ico: overlapping icon entries".to_owned());
    }
    let mut group = Vec::with_capacity(6 + n * 14);
    for w in [0, ICON_TYPE, count] {
        push_u16(&mut group, w);
    }
    for (idx, (s, e, data_len)) in spans.into_iter().enumerate() {
        let off = 6 + idx * 16;
        let data = &bytes[s..e];
        let id = u16::try_from(idx + 1).map_err(|_| "icon id exceeds u16::MAX")?;
        write_res_entry(out, RT_ICON, id, MEM_ICON, data)?;
        let (p, b) = (
            u16_le(bytes, off + 4).unwrap_or(0),
            u16_le(bytes, off + 6).unwrap_or(0),
        );
        let (planes, bpp) = resolve_icon_metrics(p, b, data);
        group.extend_from_slice(&[bytes[off], bytes[off + 1], bytes[off + 2], 0]);
        push_u16(&mut group, planes);
        push_u16(&mut group, bpp);
        push_u32(&mut group, data_len);
        push_u16(&mut group, id);
    }
    write_res_entry(out, RT_GROUP_ICON, DEFAULT_ID, MEM_GROUP_ICON, &group)
}

fn resolve_icon_metrics(planes: u16, bpp: u16, data: &[u8]) -> (u16, u16) {
    if planes != 0 && bpp != 0 {
        return (planes, bpp);
    }
    let (fp, fb) = if data.starts_with(PNG_MAGIC) {
        (1, 32)
    } else if u32_le(data, 0).is_some_and(|s| s >= 40) && data.len() >= 40 {
        (u16_le(data, 12).unwrap_or(1), u16_le(data, 14).unwrap_or(0))
    } else {
        (planes, bpp)
    };
    let p = if planes != 0 { planes } else { fp };
    let b = if bpp != 0 { bpp } else { fb };
    (p, b)
}

fn build_version_info(r: &Resources<'_>, file_type: u32) -> Result<Vec<u8>, String> {
    let internal = r
        .file_name
        .trim_end_matches(".exe")
        .trim_end_matches(".dll");
    // Canonical sorted string table order; empty values (including LegalCopyright) are omitted.
    let props = [
        ("CompanyName", r.publisher),
        ("FileDescription", r.description),
        ("FileVersion", r.version),
        ("InternalName", internal),
        ("OriginalFilename", r.file_name),
        ("ProductName", r.product),
        ("ProductVersion", r.version),
    ];
    let mut strings = Vec::with_capacity(props.len());
    for (key, value) in props {
        if value.is_empty() {
            continue;
        }
        if value.contains('\0') {
            return Err(format!("version string `{key}` must not contain NUL bytes"));
        }
        let mut raw = Vec::with_capacity((value.len() + 1) * 2);
        for u in value.encode_utf16().chain([0]) {
            push_u16(&mut raw, u);
        }
        let w_len = u16::try_from(raw.len() / 2)
            .map_err(|_| format!("version string `{key}` exceeds 65535 UTF-16 units"))?;
        strings.push(version_node(key, 1, w_len, &raw, &[])?);
    }
    let table = version_node("000004b0", 1, 0, &[], &strings)?;
    let str_info = version_node("StringFileInfo", 1, 0, &[], &[table])?;
    let var_node = version_node("Translation", 0, 4, &TRANSLATION, &[])?;
    let var_info = version_node("VarFileInfo", 1, 0, &[], &[var_node])?;

    let packed = pack(r.version);
    let (ms, ls) = ((packed >> 32) as u32, packed as u32);
    // VS_FIXEDFILEINFO: sig, struc 1.0, file/product ver, mask 0x3F, flags 0, VOS_NT_WINDOWS32.
    let mut fixed = Vec::with_capacity(52);
    for w in [VS_FFI_SIGNATURE, 0x0001_0000, ms, ls, ms, ls] {
        push_u32(&mut fixed, w);
    }
    for w in [0x3F, 0, 0x0004_0004, file_type, 0, 0, 0] {
        push_u32(&mut fixed, w);
    }
    version_node("VS_VERSION_INFO", 0, 52, &fixed, &[str_info, var_info])
}

fn version_node(
    key: &str,
    w_type: u16,
    value_len: u16,
    value: &[u8],
    children: &[Vec<u8>],
) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    for w in [0, value_len, w_type] {
        push_u16(&mut out, w);
    }
    for u in key.encode_utf16().chain([0]) {
        push_u16(&mut out, u);
    }
    align4(&mut out);
    out.extend_from_slice(value);
    for (idx, child) in children.iter().enumerate() {
        if idx > 0 || !value.is_empty() {
            align4(&mut out);
        }
        out.extend_from_slice(child);
    }
    let len = u16::try_from(out.len())
        .map_err(|_| format!("version node `{key}` exceeds 65535 bytes"))?;
    out[0..2].copy_from_slice(&len.to_le_bytes());
    Ok(out)
}

fn write_res_entry(
    out: &mut Vec<u8>,
    type_id: u16,
    name_id: u16,
    flags: u16,
    data: &[u8],
) -> Result<(), String> {
    let size = u32::try_from(data.len())
        .map_err(|_| format!("resource ({type_id}, {name_id}) exceeds u32::MAX bytes"))?;
    write_res_header(out, size, type_id, name_id, flags);
    out.extend_from_slice(data);
    align4(out);
    Ok(())
}

fn write_res_header(out: &mut Vec<u8>, size: u32, type_id: u16, name_id: u16, flags: u16) {
    push_u32(out, size);
    push_u32(out, RES_HEADER_SIZE);
    for w in [ORDINAL_MARKER, type_id, ORDINAL_MARKER, name_id] {
        push_u16(out, w);
    }
    push_u32(out, 0);
    push_u16(out, flags);
    push_u16(out, LANG_NEUTRAL);
    push_u32(out, 0);
    push_u32(out, 0);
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

fn u16_le(b: &[u8], i: usize) -> Option<u16> {
    Some(u16::from_le_bytes(
        b.get(i..i.checked_add(2)?)?.try_into().ok()?,
    ))
}

fn u32_le(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        b.get(i..i.checked_add(4)?)?.try_into().ok()?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).ok();
        }
    }

    fn make_ico(images: &[(u8, u8, u16, u16, &[u8])]) -> Vec<u8> {
        let count = u16::try_from(images.len()).expect("count");
        let mut out = Vec::new();
        for w in [0, ICON_TYPE, count] {
            push_u16(&mut out, w);
        }
        let mut off = 6 + images.len() * 16;
        for &(w, h, planes, bpp, data) in images {
            out.extend_from_slice(&[w, h, 0, 0]);
            push_u16(&mut out, planes);
            push_u16(&mut out, bpp);
            push_u32(&mut out, u32::try_from(data.len()).expect("len"));
            push_u32(&mut out, u32::try_from(off).expect("off"));
            off += data.len();
        }
        for &(_, _, _, _, data) in images {
            out.extend_from_slice(data);
        }
        out
    }

    fn parse_res(b: &[u8]) -> Vec<(u16, u16, u16, u16, &[u8])> {
        assert_eq!(b.len() % 4, 0);
        let (mut out, mut pos) = (Vec::new(), 0);
        while pos < b.len() {
            let size = u32_le(b, pos).unwrap() as usize;
            let hdr = u32_le(b, pos + 4).unwrap() as usize;
            assert_eq!(
                (hdr, u16_le(b, pos + 8), u16_le(b, pos + 12)),
                (32, Some(0xFFFF), Some(0xFFFF))
            );
            let row = (
                u16_le(b, pos + 10).unwrap(),
                u16_le(b, pos + 14).unwrap(),
                u16_le(b, pos + 20).unwrap(),
                u16_le(b, pos + 22).unwrap(),
                &b[pos + hdr..pos + hdr + size],
            );
            out.push(row);
            pos = (pos + hdr + size + 3) & !3;
        }
        out
    }

    fn node_key(node: &[u8]) -> (String, usize) {
        let (mut units, mut pos) = (Vec::new(), 6);
        while let Some(u) = u16_le(node, pos) {
            pos += 2;
            if u == 0 {
                break;
            }
            units.push(u);
        }
        (String::from_utf16(&units).unwrap(), (pos + 3) & !3)
    }

    fn version_strings(ver: &[u8]) -> Vec<(String, String, u16)> {
        let (rk, vo) = node_key(ver);
        assert_eq!(rk, "VS_VERSION_INFO");
        let (mut pos, mut out, mut saw_var) = ((vo + 52 + 3) & !3, Vec::new(), false);
        while pos < ver.len() {
            let clen = u16_le(ver, pos).unwrap() as usize;
            let child = &ver[pos..pos + clen];
            let (key, sub) = node_key(child);
            if key == "StringFileInfo" {
                let tlen = u16_le(child, sub).unwrap() as usize;
                let tbl = &child[sub..sub + tlen];
                let (tk, mut sp) = node_key(tbl);
                assert_eq!(tk, "000004b0");
                while sp < tbl.len() {
                    let slen = u16_le(tbl, sp).unwrap() as usize;
                    let wv = u16_le(tbl, sp + 2).unwrap();
                    let (sk, svo) = node_key(&tbl[sp..sp + slen]);
                    let u: Vec<u16> = tbl[sp + svo..sp + slen]
                        .chunks_exact(2)
                        .map(|c| u16::from_le_bytes([c[0], c[1]]))
                        .collect();
                    assert_eq!(u.last(), Some(&0));
                    out.push((sk, String::from_utf16(&u[..u.len() - 1]).unwrap(), wv));
                    sp = (sp + slen + 3) & !3;
                }
            } else if key == "VarFileInfo" {
                let vlen = u16_le(child, sub).unwrap() as usize;
                let var = &child[sub..sub + vlen];
                let (vk, vvo) = node_key(var);
                assert_eq!(
                    (vk.as_str(), u16_le(var, 2), u16_le(var, 4)),
                    ("Translation", Some(4), Some(0))
                );
                assert_eq!(&var[vvo..vvo + 4], &TRANSLATION);
                saw_var = true;
            }
            pos = (pos + clen + 3) & !3;
        }
        assert!(saw_var);
        out
    }

    fn res_of<'a>(name: &'a str, ver: &'a str) -> Resources<'a> {
        Resources::new(Path::new("a.ico"), Path::new("a.manifest"), name, ver)
    }

    #[test]
    fn pack_versions() {
        let v = |a: u64, b: u64, c: u64, d: u64| (a << 48) | (b << 32) | (c << 16) | d;
        assert_eq!(pack("1.2.3"), v(1, 2, 3, 0));
        assert_eq!(pack("1.2.3-beta.42"), v(1, 2, 3, 42));
        assert_eq!(pack("1.2.3-rc1"), v(1, 2, 3, 1));
        assert_eq!(pack("0.0.1-alpha"), v(0, 0, 1, 0));
        assert_eq!((pack("1.0"), pack("")), (v(1, 0, 0, 0), 0));
    }

    #[test]
    fn build_res_app_and_dll() {
        let mut png = PNG_MAGIC.to_vec();
        png.push(0xAA); // odd length exercises 4-byte padding
        let mut dib = vec![0u8; 40];
        dib[0..4].copy_from_slice(&40u32.to_le_bytes());
        dib[12..14].copy_from_slice(&1u16.to_le_bytes());
        dib[14..16].copy_from_slice(&24u16.to_le_bytes());

        let ico = make_ico(&[(0, 0, 0, 0, &png), (16, 16, 0, 0, &dib)]);
        let s = res_of("app.exe", "2.4.6-rc.8").names("Caf\u{00e9} \u{1f680}", "Rune", "");
        let bytes = build_res_bytes(&ico, Some(b"<assembly/>"), &s, VFT_APP).unwrap();
        let e = parse_res(&bytes);
        let (g, v) = (e[3].4, e[4].4);
        assert_eq!(e.len(), 6);
        assert_eq!((e[0].0, e[0].1, e[0].4.len()), (0, 0, 0));
        assert_eq!((e[1].0, e[1].1, e[1].2, e[1].3), (RT_ICON, 1, MEM_ICON, 0));
        assert_eq!(
            (e[1].4, e[2].0, e[2].4),
            (png.as_slice(), RT_ICON, dib.as_slice())
        );
        assert_eq!(
            (e[3].0, e[3].2, g.len()),
            (RT_GROUP_ICON, MEM_GROUP_ICON, 34)
        );
        let gm = [u16_le(g, 10), u16_le(g, 12), u16_le(g, 24), u16_le(g, 26)];
        assert_eq!(gm, [Some(1), Some(32), Some(1), Some(24)]);
        let (_, vo) = node_key(v);
        assert_eq!((e[4].0, e[4].2), (RT_VERSION, MEM_FIXED_DATA));
        assert_eq!(u32_le(v, vo), Some(VS_FFI_SIGNATURE));
        assert_eq!(u32_le(v, vo + 8), Some(0x0002_0004));
        assert_eq!(u32_le(v, vo + 12), Some(0x0006_0008));
        assert_eq!(u32_le(v, vo + 36), Some(VFT_APP));
        let strs = version_strings(v);
        assert_eq!(strs.len(), 6);
        assert!(strs.iter().all(|(k, _, _)| k != "CompanyName"));
        assert_eq!(strs[0].1, "Caf\u{00e9} \u{1f680}");
        assert_eq!((strs[0].2, strs[2].1.as_str()), (8, "app"));
        assert_eq!((e[5].0, e[5].4), (RT_MANIFEST, b"<assembly/>".as_slice()));

        let ds = res_of("widget.dll", "1.0.0").names("", "", "Anomaly");
        let ico1 = make_ico(&[(16, 16, 1, 32, PNG_MAGIC)]);
        let dll = build_res_bytes(&ico1, None, &ds, VFT_DLL).unwrap();
        let de = parse_res(&dll);
        assert!(de.iter().all(|r| r.0 != RT_MANIFEST));
        let (_, dvo) = node_key(de[3].4);
        assert_eq!(u32_le(de[3].4, dvo + 36), Some(VFT_DLL));
        let dstrs = version_strings(de[3].4);
        assert_eq!(dstrs[0].1, "Anomaly");
        assert_eq!(dstrs[2].1, "widget");
    }

    #[test]
    fn rejects_invalid_ico_and_nul_strings() {
        let mut oob = make_ico(&[(16, 16, 1, 32, &[1, 2, 3, 4])]);
        oob.pop();
        let zero = make_ico(&[(16, 16, 1, 32, &[])]);
        let s = res_of("app.exe", "1.0.0");
        let bads: [&[u8]; 7] = [
            &[0, 0],
            &[1, 0, 1, 0, 1, 0],
            &[0, 0, 2, 0, 1, 0],
            &[0, 0, 1, 0, 0, 0],
            &[0, 0, 1, 0, 1, 0, 0, 0],
            &zero,
            &oob,
        ];
        for bad in bads {
            assert!(build_res_bytes(bad, None, &s, VFT_APP).is_err());
        }
        let mut ov = make_ico(&[
            (16, 16, 1, 32, &[1, 2, 3, 4]),
            (32, 32, 1, 32, &[5, 6, 7, 8]),
        ]);
        ov[34..38].copy_from_slice(&40u32.to_le_bytes()); // overlaps entry 0 (38..42)
        let ov_err = build_res_bytes(&ov, None, &s, VFT_APP).unwrap_err();
        assert!(ov_err.contains("overlapping"));
        let nul = s.names("bad\0name", "", "");
        let ico = make_ico(&[(16, 16, 1, 32, PNG_MAGIC)]);
        let err = build_res_bytes(&ico, None, &nul, VFT_APP).unwrap_err();
        assert!(err.contains("NUL"));
    }

    #[test]
    fn emit_for_target_msvc_and_unsupported_env() {
        let dir = std::env::temp_dir().join(format!("rune_update_res_{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        let (pkg, out) = (dir.join("pkg"), dir.join("out"));
        fs::create_dir_all(&pkg).unwrap();
        fs::create_dir_all(&out).unwrap();
        let _guard = TempDir(dir);
        fs::write(pkg.join("a.ico"), make_ico(&[(16, 16, 1, 32, PNG_MAGIC)])).unwrap();
        fs::write(pkg.join("a.manifest"), b"<assembly/>").unwrap();
        let r = res_of("app.exe", "1.0.0");
        let wr = OsStr::new("wr");
        let run =
            |e: &str| emit_for_target(&r, true, VFT_APP, &out, Some(&pkg), e, Some("x86_64"), wr);
        assert!(run("musl").is_err());
        assert!(!out.join("main_res.res").exists());
        let res = out.join("main_res.res");
        let want = [format!("cargo:rustc-link-arg={}", res.display())];
        assert_eq!(run("msvc").unwrap(), want);
        let first = fs::read(&res).unwrap();
        assert_eq!(run("msvc").unwrap(), want);
        assert_eq!(fs::read(&res).unwrap(), first);
        assert!(!out.join("main_res.o").exists() && !out.join("main_res.o.stamp").exists());
    }

    #[test]
    fn resolve_windres_rules() {
        let wr = |w: Option<&str>, c: Option<&str>, h: &str, t: &str, m: bool| {
            resolve_windres(w.map(OsStr::new), c.map(OsStr::new), Some(h), Some(t), m)
                .into_string()
                .unwrap()
        };
        let lnx = "x86_64-unknown-linux-gnu";
        let (g64, m64) = ("x86_64-pc-windows-gnu", "x86_64-pc-windows-msvc");
        let cross = |t: &str| wr(None, None, lnx, t, false);
        assert_eq!(wr(Some("/opt/wr"), Some("x-"), "h", "t", false), "/opt/wr");
        assert_eq!(wr(None, Some("cc-"), "h", "t", false), "cc-windres");
        assert_eq!(wr(None, None, g64, g64, false), "windres");
        assert_eq!(wr(None, None, m64, g64, true), "windres");
        assert_eq!(cross(g64), "x86_64-w64-mingw32-windres");
        assert_eq!(cross("i686-pc-windows-gnu"), "i686-w64-mingw32-windres");
        assert_eq!(cross("aarch64-pc-windows-gnu"), "llvm-windres");
        assert_eq!(cross("x86_64-pc-windows-gnullvm"), "llvm-windres");
        assert_eq!(cross("thumbv7a-none-eabi"), "windres");
        let ta = |w: &str, a: &str| windres_target_args(OsStr::new(w), Some(a));
        let x64 = ["--target", "pe-x86-64"];
        assert_eq!(ta("windres", "x86_64"), x64.as_slice());
        assert_eq!(ta("windres", "x86"), ["--target", "pe-i386"].as_slice());
        let arm = ["--target", "aarch64-w64-mingw32"];
        assert_eq!(ta("llvm-windres", "aarch64"), arm.as_slice());
        assert_eq!(ta("/usr/bin/llvm-windres-18", "aarch64"), arm.as_slice());
        assert!(ta("aarch64-w64-mingw32-windres", "aarch64").is_empty());
    }

    #[test]
    fn rerun_env_directives_only_for_gnu() {
        assert_eq!(
            rerun_env_directives("gnu"),
            [
                "cargo:rerun-if-env-changed=WINDRES",
                "cargo:rerun-if-env-changed=CROSS_COMPILE",
            ]
            .as_slice()
        );
        assert!(rerun_env_directives("msvc").is_empty());
        assert!(rerun_env_directives("musl").is_empty());
        assert!(rerun_env_directives("").is_empty());
    }

    #[cfg(unix)]
    fn make_fake_windres(dir: &Path, name: &str, payload: Option<&str>) -> PathBuf {
        use std::os::unix::fs::PermissionsExt as _;
        let path = dir.join(name);
        let mut script =
            "#!/bin/sh\nd=$(dirname \"$0\")\necho x >> \"$d/calls.log\"\n".to_owned();
        match payload {
            Some(data) => {
                script.push_str("printf '%s' '");
                script.push_str(data);
                script.push_str("' > \"$d/out/main_res.o\"\n");
            }
            None => script.push_str("exit 1\n"),
        }
        fs::write(&path, script).unwrap();
        let mut perms = fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&path, perms).unwrap();
        path
    }

    #[cfg(windows)]
    fn make_fake_windres(dir: &Path, name: &str, payload: Option<&str>) -> PathBuf {
        let path = dir.join(format!("{name}.cmd"));
        let mut script = "@echo off\r\n>>\"%~dp0calls.log\" echo x\r\n".to_owned();
        match payload {
            Some(data) => {
                script.push_str(">\"%~dp0out\\main_res.o\" echo ");
                script.push_str(data);
                script.push_str("\r\n");
            }
            None => script.push_str("exit /b 1\r\n"),
        }
        fs::write(&path, script).unwrap();
        path
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn emit_for_target_gnu_skips_and_invalidates() {
        let dir = std::env::temp_dir().join(format!("rune_update_res_gnu_{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        let (pkg, out) = (dir.join("pkg"), dir.join("out"));
        fs::create_dir_all(&pkg).unwrap();
        fs::create_dir_all(&out).unwrap();
        let wr_a = make_fake_windres(&dir, "wr_a", Some("alpha"));
        let wr_b = make_fake_windres(&dir, "wr_b", Some("beta"));
        let wr_fail = make_fake_windres(&dir, "wr_fail", None);
        let log = dir.join("calls.log");
        let _guard = TempDir(dir);
        fs::write(pkg.join("a.ico"), make_ico(&[(16, 16, 1, 32, PNG_MAGIC)])).unwrap();
        fs::write(pkg.join("a.manifest"), b"<assembly/>").unwrap();
        let (obj, stamp) = (out.join("main_res.o"), out.join("main_res.o.stamp"));
        let want = [
            format!("cargo:rustc-link-search=native={}", out.display()),
            format!("cargo:rustc-link-arg={}", obj.display()),
        ];
        let calls = || fs::read_to_string(&log).map_or(0, |s| s.lines().count());
        let obj_text = || fs::read_to_string(&obj).unwrap().trim().to_owned();
        let run = |ver: &str, wr: &Path, arch: &str| {
            let r = res_of("app.exe", ver);
            emit_for_target(
                &r,
                true,
                VFT_APP,
                &out,
                Some(&pkg),
                "gnu",
                Some(arch),
                wr.as_os_str(),
            )
        };

        assert_eq!(run("1.0.0", &wr_a, "x86_64").unwrap(), want);
        assert_eq!(calls(), 1);
        assert_eq!(obj_text(), "alpha");
        assert!(stamp.is_file());
        // Identical `.res`, tool, arch, and non-empty `main_res.o` skip invoking `windres`.
        assert_eq!(run("1.0.0", &wr_a, "x86_64").unwrap(), want);
        assert_eq!(calls(), 1);
        // Missing stamp, empty `main_res.o`, or missing `main_res.o` force a rebuild.
        fs::remove_file(&stamp).unwrap();
        assert_eq!(run("1.0.0", &wr_a, "x86_64").unwrap(), want);
        assert_eq!((calls(), stamp.is_file()), (2, true));
        fs::write(&obj, b"").unwrap();
        assert_eq!(run("1.0.0", &wr_a, "x86_64").unwrap(), want);
        assert_eq!(calls(), 3);
        assert_eq!(obj_text(), "alpha");
        fs::remove_file(&obj).unwrap();
        assert_eq!(run("1.0.0", &wr_a, "x86_64").unwrap(), want);
        assert_eq!(calls(), 4);
        assert_eq!(obj_text(), "alpha");
        // Switching tool or target arch invalidates the stamp and rebuilds once.
        assert_eq!(run("1.0.0", &wr_b, "x86_64").unwrap(), want);
        assert_eq!(calls(), 5);
        assert_eq!(obj_text(), "beta");
        assert_eq!(run("1.0.0", &wr_b, "x86_64").unwrap(), want);
        assert_eq!(calls(), 5);
        assert_eq!(run("1.0.0", &wr_b, "x86").unwrap(), want);
        assert_eq!(calls(), 6);
        // Changing `.res` content rebuilds.
        assert_eq!(run("2.0.0", &wr_b, "x86").unwrap(), want);
        assert_eq!(calls(), 7);
        // A failing run after `.res` changes clears the stamp so retrying with the prior tool runs.
        assert!(run("3.0.0", &wr_fail, "x86").is_err());
        assert_eq!((calls(), stamp.exists()), (8, false));
        assert_eq!(run("3.0.0", &wr_b, "x86").unwrap(), want);
        assert_eq!(calls(), 9);
        // A failing tool switch clears the stamp so switching back to the prior tool runs.
        assert!(run("3.0.0", &wr_fail, "x86").is_err());
        assert_eq!((calls(), stamp.exists()), (10, false));
        assert_eq!(run("3.0.0", &wr_b, "x86").unwrap(), want);
        assert_eq!(calls(), 11);
        assert_eq!(run("3.0.0", &wr_b, "x86").unwrap(), want);
        assert_eq!(calls(), 11);
    }
}
