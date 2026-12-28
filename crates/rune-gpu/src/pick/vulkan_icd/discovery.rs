//! Vulkan loader overrides and bounded ICD manifest discovery.

use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};

/// Maximum number of unique `vulkan/icd.d` directories scanned per process.
#[doc(hidden)] pub const MAX_MANIFEST_DIRS: usize = 32;
/// Maximum number of directory entries inspected in any single `vulkan/icd.d` directory.
#[doc(hidden)] pub const MAX_DIR_ENTRIES_PER_DIR: usize = 256;
/// Maximum number of matching ICD JSON manifests opened and parsed across all directories.
#[doc(hidden)] pub const MAX_MANIFEST_FILES: usize = 32;
/// Maximum size in bytes of any single matching ICD JSON manifest (real manifests are ~200 B).
#[doc(hidden)] pub const MAX_MANIFEST_BYTES: u64 = 64 * 1024;
/// Maximum number of candidate ICD library paths returned for direct loading.
#[doc(hidden)] pub const MAX_CANDIDATE_LIBS: usize = 8;

/// Process environment variables that explicitly override adapter, driver, or layer selection.
/// When any of these is actively set (non-empty, or for `DRI_PRIME` a selector accepted by
/// `dri_prime::parse`), direct driver loading is bypassed completely so the user's configuration
/// takes full effect.
#[doc(hidden)] pub const OVERRIDE_ENV_VARS: &[&str] = &[
    "WGPU_ADAPTER_NAME",
    "WGPU_POWER_PREF",
    "DRI_PRIME",
    "VK_ICD_FILENAMES",
    "VK_DRIVER_FILES",
    "VK_ADD_DRIVER_FILES",
    "VK_LOADER_DRIVERS_SELECT",
    "VK_LOADER_DRIVERS_DISABLE",
    "VK_LOADER_SETTINGS_OVERRIDE",
    "VK_INSTANCE_LAYERS",
    "VK_LOADER_LAYERS_ENABLE",
    "VK_LOADER_LAYERS_DISABLE",
];

/// Returns `true` if any variable in [`OVERRIDE_ENV_VARS`] is actively set.
///
/// Most variables count whenever non-empty. `DRI_PRIME` counts only when it parses as an active
/// selector, so empty, `0`, non-UTF-8, and malformed values that leave adapter selection unchanged
/// still allow direct driver loading without waking other GPUs.
#[doc(hidden)] pub fn has_override_env(lookup: impl Fn(&str) -> Option<OsString>) -> bool {
    OVERRIDE_ENV_VARS.iter().any(|&name| {
        lookup(name).is_some_and(|val| {
            if name == "DRI_PRIME" {
                val.to_str().and_then(super::super::dri_prime::parse).is_some()
            } else {
                !val.is_empty()
            }
        })
    })
}

/// Checks [`has_override_env`] against the current process environment.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[doc(hidden)] pub fn has_override_env_process() -> bool {
    static OVERRIDE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OVERRIDE.get_or_init(|| has_override_env(rune_core::env::var_os))
}

/// Maps a Linux DRM kernel driver name (the file name of
/// `/sys/dev/char/<maj>:<min>/device/driver`) to the matching Vulkan ICD manifest filename
/// prefixes. Returns `None` for unknown drivers so Rune falls back to loading all drivers.
#[doc(hidden)] pub fn icd_prefixes(kernel_driver: &str) -> Option<&'static [&'static str]> {
    match kernel_driver {
        "i915" | "xe" => Some(&["intel_icd", "intel_hasvk_icd"]),
        "amdgpu" => Some(&["radeon_icd", "amd_icd", "amd_pro_icd"]),
        "nvidia" => Some(&["nvidia_icd"]),
        "nouveau" => Some(&["nouveau_icd"]),
        "msm" => Some(&["freedreno_icd"]),
        "panfrost" | "panthor" => Some(&["panfrost_icd"]),
        "v3d" => Some(&["broadcom_icd"]),
        "asahi" => Some(&["asahi_icd"]),
        "powervr" => Some(&["powervr_mesa_icd", "powervr_icd"]),
        "virtio_gpu" => Some(&["virtio_icd"]),
        _ => None,
    }
}

/// Standard multiarch Debian/freedesktop SDK triple for Flatpak's GL extension path.
#[doc(hidden)] pub fn flatpak_gl_arch_triple(target_arch: &str) -> Option<&'static str> {
    match target_arch {
        "x86_64" => Some("x86_64-linux-gnu"),
        "aarch64" => Some("aarch64-linux-gnu"),
        "x86" => Some("i386-linux-gnu"),
        "arm" => Some("arm-linux-gnueabihf"),
        "riscv64" => Some("riscv64-linux-gnu"),
        "powerpc64" => Some("powerpc64le-linux-gnu"),
        _ => None,
    }
}

fn is_xdg_path(entry: &str) -> bool {
    !entry.is_empty() && (entry.starts_with('/') || Path::new(entry).is_absolute())
}

fn push_unique_icd_dir(out: &mut Vec<PathBuf>, base: &Path) {
    if out.len() >= MAX_MANIFEST_DIRS {
        return;
    }
    let dir = base.join("vulkan").join("icd.d");
    if !out.contains(&dir) {
        out.push(dir);
    }
}

/// Standard Linux Vulkan ICD manifest directories in Vulkan-Loader priority order, including
/// NixOS (`/run/opengl-driver/share`) and Flatpak (`/usr/lib/<triple>/GL`).
///
/// Parameterized over `env` and `target_arch` so tests can exercise every path rule on any
/// platform without mutating the process environment.
#[doc(hidden)] pub fn icd_search_dirs(
    env: impl Fn(&str) -> Option<String>,
    target_arch: &str,
) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let home = env("HOME").filter(|h| is_xdg_path(h));

    // 1. $XDG_CONFIG_HOME or $HOME/.config
    if let Some(cfg_home) = env("XDG_CONFIG_HOME").filter(|p| is_xdg_path(p)) {
        push_unique_icd_dir(&mut dirs, Path::new(&cfg_home));
    } else if let Some(home) = &home {
        push_unique_icd_dir(&mut dirs, &Path::new(home).join(".config"));
    }

    // 2. $XDG_CONFIG_DIRS or /etc/xdg
    let cfg_dirs = env("XDG_CONFIG_DIRS").filter(|s| !s.is_empty());
    let cfg_list = cfg_dirs.as_deref().unwrap_or("/etc/xdg");
    let mut added_cfg = false;
    for part in cfg_list.split(':') {
        if is_xdg_path(part) {
            push_unique_icd_dir(&mut dirs, Path::new(part));
            added_cfg = true;
        }
    }
    if !added_cfg {
        push_unique_icd_dir(&mut dirs, Path::new("/etc/xdg"));
    }

    // 3. /etc
    push_unique_icd_dir(&mut dirs, Path::new("/etc"));

    // 4. $XDG_DATA_HOME or $HOME/.local/share
    if let Some(data_home) = env("XDG_DATA_HOME").filter(|p| is_xdg_path(p)) {
        push_unique_icd_dir(&mut dirs, Path::new(&data_home));
    } else if let Some(home) = &home {
        push_unique_icd_dir(&mut dirs, &Path::new(home).join(".local").join("share"));
    }

    // 5. $XDG_DATA_DIRS or /usr/local/share:/usr/share
    let data_dirs = env("XDG_DATA_DIRS").filter(|s| !s.is_empty());
    let data_list = data_dirs.as_deref().unwrap_or("/usr/local/share:/usr/share");
    let mut added_data = false;
    for part in data_list.split(':') {
        if is_xdg_path(part) {
            push_unique_icd_dir(&mut dirs, Path::new(part));
            added_data = true;
        }
    }
    if !added_data {
        push_unique_icd_dir(&mut dirs, Path::new("/usr/local/share"));
        push_unique_icd_dir(&mut dirs, Path::new("/usr/share"));
    }

    // 6. NixOS (/run/opengl-driver/share) and Flatpak (/usr/lib/<arch>-linux-gnu/GL).
    push_unique_icd_dir(&mut dirs, Path::new("/run/opengl-driver/share"));
    if let Some(triple) = flatpak_gl_arch_triple(target_arch) {
        push_unique_icd_dir(&mut dirs, &Path::new("/usr/lib").join(triple).join("GL"));
    }

    dirs
}

/// Counts of filesystem operations performed by [`scan_candidate_libraries`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct ScanStats {
    pub dirs_checked: usize,
    pub manifests_read: usize,
}

/// Outcome of parsing a single ICD JSON manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum ParsedManifest {
    /// Manifest matches this target's pointer width and provides a resolved library path.
    Library(PathBuf),
    /// Valid manifest that intentionally does not apply (different `library_arch` or
    /// `is_portability_driver: true`).
    Skip,
    /// Malformed or incomplete manifest — triggers total fallback so Rune does not guess.
    Invalid,
}

/// Parses one Vulkan ICD manifest JSON body, filtering optional `ICD.library_arch` against
/// `target_pointer_width` (`"64"` or `"32"`) and resolving relative `ICD.library_path`
/// values against `manifest_dir`.
#[doc(hidden)] pub fn parse_manifest_json(
    bytes: &[u8],
    manifest_dir: &Path,
    target_pointer_width: &str,
) -> ParsedManifest {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return ParsedManifest::Invalid;
    };
    let mut scan = JsonScan { bytes: text.as_bytes(), pos: 0 };
    let Some(icd) = scan.parse_manifest_root() else {
        return ParsedManifest::Invalid;
    };
    match icd.is_portability_driver {
        Field::WrongType => return ParsedManifest::Invalid,
        Field::Valid(true) => return ParsedManifest::Skip,
        Field::Missing | Field::Valid(false) => {}
    }
    match icd.library_arch {
        Field::WrongType => return ParsedManifest::Invalid,
        Field::Valid(ref arch) if arch != target_pointer_width => return ParsedManifest::Skip,
        Field::Missing | Field::Valid(_) => {}
    }
    match icd.library_path {
        Field::Valid(ref p) if !p.is_empty() => {
            ParsedManifest::Library(resolve_library_path(p, manifest_dir))
        }
        Field::Missing | Field::Valid(_) | Field::WrongType => ParsedManifest::Invalid,
    }
}

enum Field<T> {
    Missing,
    Valid(T),
    WrongType,
}

struct IcdFields {
    is_portability_driver: Field<bool>,
    library_arch: Field<String>,
    library_path: Field<String>,
}

const MAX_JSON_DEPTH: usize = 64;

/// Zero-DOM RFC 8259 scanner extracting `ICD.{library_path, library_arch, is_portability_driver}`
/// while validating the full manifest syntax.
struct JsonScan<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonScan<'a> {
    fn skip_ws(&mut self) {
        while let Some(&b) = self.bytes.get(self.pos) {
            if matches!(b, b' ' | b'\t' | b'\n' | b'\r') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn eat(&mut self, expected: u8) -> bool {
        if self.peek() == Some(expected) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn parse_manifest_root(&mut self) -> Option<IcdFields> {
        self.skip_ws();
        if !self.eat(b'{') {
            return None;
        }
        let mut icd: Option<Option<IcdFields>> = None;
        self.skip_ws();
        if !self.eat(b'}') {
            loop {
                self.skip_ws();
                let key = self.parse_string()?;
                self.skip_ws();
                if !self.eat(b':') {
                    return None;
                }
                self.skip_ws();
                if key == "ICD" {
                    if self.peek() == Some(b'{') {
                        icd = Some(Some(self.parse_icd_object()?));
                    } else {
                        self.skip_value(1)?;
                        icd = Some(None);
                    }
                } else {
                    self.skip_value(1)?;
                }
                self.skip_ws();
                if self.eat(b',') {
                    continue;
                }
                if self.eat(b'}') {
                    break;
                }
                return None;
            }
        }
        self.skip_ws();
        if self.pos != self.bytes.len() {
            return None;
        }
        icd.flatten()
    }

    fn parse_icd_object(&mut self) -> Option<IcdFields> {
        self.pos += 1; // '{'
        let mut out = IcdFields {
            is_portability_driver: Field::Missing,
            library_arch: Field::Missing,
            library_path: Field::Missing,
        };
        self.skip_ws();
        if self.eat(b'}') {
            return Some(out);
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            if !self.eat(b':') {
                return None;
            }
            self.skip_ws();
            match key.as_str() {
                "is_portability_driver" => {
                    out.is_portability_driver = match self.peek() {
                        Some(b't') if self.eat_literal(b"true") => Field::Valid(true),
                        Some(b'f') if self.eat_literal(b"false") => Field::Valid(false),
                        _ => {
                            self.skip_value(2)?;
                            Field::WrongType
                        }
                    };
                }
                "library_arch" => {
                    out.library_arch = if self.peek() == Some(b'"') {
                        Field::Valid(self.parse_string()?)
                    } else {
                        self.skip_value(2)?;
                        Field::WrongType
                    };
                }
                "library_path" => {
                    out.library_path = if self.peek() == Some(b'"') {
                        Field::Valid(self.parse_string()?)
                    } else {
                        self.skip_value(2)?;
                        Field::WrongType
                    };
                }
                _ => self.skip_value(2)?,
            }
            self.skip_ws();
            if self.eat(b',') {
                continue;
            }
            if self.eat(b'}') {
                return Some(out);
            }
            return None;
        }
    }

    fn eat_literal(&mut self, lit: &[u8]) -> bool {
        if self.bytes[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            true
        } else {
            false
        }
    }

    fn parse_hex4(&mut self) -> Option<u16> {
        let slice = self.bytes.get(self.pos..self.pos + 4)?;
        let mut val = 0u16;
        for &b in slice {
            let d = match b {
                b'0'..=b'9' => b - b'0',
                b'a'..=b'f' => b - b'a' + 10,
                b'A'..=b'F' => b - b'A' + 10,
                _ => return None,
            };
            val = (val << 4) | u16::from(d);
        }
        self.pos += 4;
        Some(val)
    }

    fn parse_string(&mut self) -> Option<String> {
        if !self.eat(b'"') {
            return None;
        }
        let start = self.pos;
        let mut out: Option<String> = None;
        let mut chunk_start = start;
        while let Some(&b) = self.bytes.get(self.pos) {
            match b {
                b'"' => {
                    let tail = std::str::from_utf8(&self.bytes[chunk_start..self.pos]).ok()?;
                    self.pos += 1;
                    return Some(match out {
                        Some(mut s) => {
                            s.push_str(tail);
                            s
                        }
                        None => tail.to_owned(),
                    });
                }
                0x00..=0x1f => return None,
                b'\\' => {
                    let prefix = std::str::from_utf8(&self.bytes[chunk_start..self.pos]).ok()?;
                    let buf = out.get_or_insert_with(|| String::with_capacity(self.pos - start + 16));
                    buf.push_str(prefix);
                    self.pos += 1;
                    let esc = *self.bytes.get(self.pos)?;
                    self.pos += 1;
                    match esc {
                        b'"' => buf.push('"'),
                        b'\\' => buf.push('\\'),
                        b'/' => buf.push('/'),
                        b'b' => buf.push('\u{08}'),
                        b'f' => buf.push('\u{0c}'),
                        b'n' => buf.push('\n'),
                        b'r' => buf.push('\r'),
                        b't' => buf.push('\t'),
                        b'u' => {
                            let code = self.parse_hex4()?;
                            let ch = if (0xD800..=0xDBFF).contains(&code) {
                                if !self.eat_literal(b"\\u") {
                                    return None;
                                }
                                let low = self.parse_hex4()?;
                                if !(0xDC00..=0xDFFF).contains(&low) {
                                    return None;
                                }
                                let cp = 0x10000
                                    + ((u32::from(code - 0xD800) << 10) | u32::from(low - 0xDC00));
                                char::from_u32(cp)?
                            } else if (0xDC00..=0xDFFF).contains(&code) {
                                return None;
                            } else {
                                char::from_u32(u32::from(code))?
                            };
                            buf.push(ch);
                        }
                        _ => return None,
                    }
                    chunk_start = self.pos;
                }
                _ => self.pos += 1,
            }
        }
        None
    }

    fn skip_value(&mut self, depth: usize) -> Option<()> {
        if depth > MAX_JSON_DEPTH {
            return None;
        }
        self.skip_ws();
        match self.peek()? {
            b'"' => {
                let _ = self.parse_string()?;
                Some(())
            }
            b'{' => {
                self.pos += 1;
                self.skip_ws();
                if self.eat(b'}') {
                    return Some(());
                }
                loop {
                    self.skip_ws();
                    let _ = self.parse_string()?;
                    self.skip_ws();
                    if !self.eat(b':') {
                        return None;
                    }
                    self.skip_value(depth + 1)?;
                    self.skip_ws();
                    if self.eat(b',') {
                        continue;
                    }
                    return self.eat(b'}').then_some(());
                }
            }
            b'[' => {
                self.pos += 1;
                self.skip_ws();
                if self.eat(b']') {
                    return Some(());
                }
                loop {
                    self.skip_value(depth + 1)?;
                    self.skip_ws();
                    if self.eat(b',') {
                        continue;
                    }
                    return self.eat(b']').then_some(());
                }
            }
            b't' => self.eat_literal(b"true").then_some(()),
            b'f' => self.eat_literal(b"false").then_some(()),
            b'n' => self.eat_literal(b"null").then_some(()),
            b'-' | b'0'..=b'9' => self.skip_number(),
            _ => None,
        }
    }

    fn skip_number(&mut self) -> Option<()> {
        let start = self.pos;
        self.eat(b'-');
        match self.peek()? {
            b'0' => {
                self.pos += 1;
            }
            b'1'..=b'9' => {
                self.pos += 1;
                while self.peek().is_some_and(|b| b.is_ascii_digit()) {
                    self.pos += 1;
                }
            }
            _ => return None,
        }
        if self.eat(b'.') {
            if !self.peek().is_some_and(|b| b.is_ascii_digit()) {
                return None;
            }
            while self.peek().is_some_and(|b| b.is_ascii_digit()) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !self.peek().is_some_and(|b| b.is_ascii_digit()) {
                return None;
            }
            while self.peek().is_some_and(|b| b.is_ascii_digit()) {
                self.pos += 1;
            }
        }
        let num_str = std::str::from_utf8(&self.bytes[start..self.pos]).ok()?;
        num_str.parse::<f64>().ok().is_some_and(f64::is_finite).then_some(())
    }
}

/// Resolves an ICD manifest's `library_path` following Vulkan-Loader rules:
/// - Absolute paths are kept as-is.
/// - Paths containing a separator (`/` or `\`) are resolved relative to `manifest_dir`.
/// - Bare library names (e.g. `libvulkan_intel.so`) are kept as-is for `dlopen`'s linker search.
#[doc(hidden)] pub fn resolve_library_path(library_path: &str, manifest_dir: &Path) -> PathBuf {
    let path = Path::new(library_path);
    if path.is_absolute() || library_path.starts_with('/') {
        PathBuf::from(library_path)
    } else if library_path.contains('/') || library_path.contains('\\') {
        manifest_dir.join(library_path)
    } else {
        PathBuf::from(library_path)
    }
}

fn manifest_matches_prefixes(file_name: &str, prefixes: &[&str]) -> bool {
    file_name.ends_with(".json") && prefixes.iter().any(|prefix| file_name.starts_with(prefix))
}

/// Reads at most `MAX_MANIFEST_BYTES` from a regular file. Returns `None` if the file cannot
/// be opened, is not a regular file, or exceeds `MAX_MANIFEST_BYTES`.
fn read_bounded_manifest(path: &Path) -> Option<Vec<u8>> {
    let file = std::fs::File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_MANIFEST_BYTES {
        return None;
    }
    let mut buf = Vec::with_capacity(meta.len().min(MAX_MANIFEST_BYTES) as usize);
    let mut limited = file.take(MAX_MANIFEST_BYTES + 1);
    limited.read_to_end(&mut buf).ok()?;
    if buf.len() as u64 > MAX_MANIFEST_BYTES {
        return None;
    }
    Some(buf)
}

/// Scans `dirs` (bounded by [`MAX_MANIFEST_DIRS`], [`MAX_DIR_ENTRIES_PER_DIR`],
/// [`MAX_MANIFEST_FILES`], and [`MAX_MANIFEST_BYTES`]) for JSON manifests matching
/// `kernel_driver` and returns deduplicated candidate ICD library paths in directory priority
/// order.
///
/// Returns `None` on any doubt: unknown kernel driver, unreadable or oversized or malformed
/// matching manifest, or exceeding the manifest-file bound. Missing search directories are normal
/// and skipped silently.
#[doc(hidden)] pub fn scan_candidate_libraries(
    kernel_driver: &str,
    dirs: &[PathBuf],
    target_pointer_width: &str,
) -> Option<(Vec<PathBuf>, ScanStats)> {
    let prefixes = icd_prefixes(kernel_driver)?;
    let mut libraries = Vec::new();
    let mut stats = ScanStats::default();

    for dir in dirs.iter().take(MAX_MANIFEST_DIRS) {
        stats.dirs_checked += 1;
        let read_dir = match std::fs::read_dir(dir) {
            Ok(iter) => iter,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) if err.kind() == std::io::ErrorKind::NotADirectory => continue,
            Err(_) => continue,
        };

        let mut matching_files = Vec::new();
        for (seen, entry) in read_dir.enumerate() {
            if seen >= MAX_DIR_ENTRIES_PER_DIR {
                break;
            }
            let Ok(entry) = entry else { continue };
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else { continue };
            if manifest_matches_prefixes(name_str, prefixes) {
                // The path ends in this (UTF-8) name: sort by it below instead of cloning it.
                matching_files.push(entry.path());
            }
        }
        // Deterministic ordering within each directory across filesystems. Names in one directory
        // are unique, so the unstable sort is exact; a UTF-8 `OsStr` orders as its `str` bytes.
        rune_core::sort::small_sort_unstable_by(&mut matching_files, |a, b| {
            a.file_name() < b.file_name()
        });

        for manifest_path in matching_files {
            if stats.manifests_read >= MAX_MANIFEST_FILES {
                return None;
            }
            stats.manifests_read += 1;
            let bytes = read_bounded_manifest(&manifest_path)?;
            match parse_manifest_json(&bytes, dir, target_pointer_width) {
                ParsedManifest::Library(lib_path) => {
                    if !libraries.contains(&lib_path) && libraries.len() < MAX_CANDIDATE_LIBS {
                        libraries.push(lib_path);
                    }
                }
                ParsedManifest::Skip => {}
                ParsedManifest::Invalid => return None,
            }
        }
    }

    Some((libraries, stats))
}

/// Discovers candidate ICD library paths on the current Linux host for `kernel_driver`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[doc(hidden)] pub fn discover_candidate_libraries(kernel_driver: &str) -> Option<Vec<PathBuf>> {
    let dirs = icd_search_dirs(rune_core::env::var, std::env::consts::ARCH);
    let pointer_width = if cfg!(target_pointer_width = "64") {
        "64"
    } else if cfg!(target_pointer_width = "32") {
        "32"
    } else {
        return None;
    };
    scan_candidate_libraries(kernel_driver, &dirs, pointer_width).map(|(libs, _)| libs)
}
