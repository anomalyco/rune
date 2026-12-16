//! Shared pure-Rust XCursor theme parser and process-lifetime bounded cache for Wayland and X11.
//!
//! Resolves `XCURSOR_SIZE`, `XCURSOR_THEME`, `XCURSOR_PATH`, `HOME`, and existing theme cursor
//! directories once via `OnceLock`, and caches parsed cursor bitmaps within a bounded entry/byte
//! budget so frame-loop cursor switches perform zero environment lookups and zero filesystem I/O
//! after first load.

use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use crate::cursor::CursorIcon;

/// Maximum XCursor file size read from disk (8 MiB) to guard against corrupt/oversized files.
const MAX_XCURSOR_FILE_BYTES: u64 = 8 * 1024 * 1024;
/// Maximum cached `(icon, target_size)` entries retained in process memory.
const MAX_CACHE_ENTRIES: usize = 64;
/// Maximum total decoded ARGB bitmap bytes retained across cached entries (16 MiB).
const MAX_CACHE_BYTES: usize = 16 * 1024 * 1024;

/// Parsed XCursor image frame (premultiplied little-endian ARGB8888 as stored on disk).
pub(crate) struct XCursorImage {
    pub(crate) width: i32,
    pub(crate) height: i32,
    pub(crate) xhot: i32,
    pub(crate) yhot: i32,
    pub(crate) argb: Vec<u8>,
}

struct XCursorConfig {
    base_size: u32,
    cursor_dirs: Vec<PathBuf>,
}

pub(crate) struct BoundedXCursorCache {
    entries: HashMap<(CursorIcon, u32), Option<Arc<XCursorImage>>>,
    order: VecDeque<(CursorIcon, u32)>,
    total_bytes: usize,
    max_entries: usize,
    max_bytes: usize,
}

impl BoundedXCursorCache {
    pub(crate) fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            total_bytes: 0,
            max_entries: max_entries.max(1),
            max_bytes,
        }
    }

    pub(crate) fn get(&self, key: &(CursorIcon, u32)) -> Option<&Option<Arc<XCursorImage>>> {
        self.entries.get(key)
    }

    pub(crate) fn insert(&mut self, key: (CursorIcon, u32), value: Option<Arc<XCursorImage>>) {
        let new_bytes = value.as_ref().map_or(0, |img| img.argb.len());
        if new_bytes > self.max_bytes {
            return;
        }
        if let Some(prev) = self.entries.remove(&key) {
            self.total_bytes -= prev.as_ref().map_or(0, |img| img.argb.len());
            self.order.retain(|k| k != &key);
        }
        while !self.order.is_empty()
            && (self.entries.len() >= self.max_entries
                || self.total_bytes.saturating_add(new_bytes) > self.max_bytes)
        {
            if let Some(oldest) = self.order.pop_front()
                && let Some(evicted) = self.entries.remove(&oldest)
            {
                self.total_bytes -= evicted.as_ref().map_or(0, |img| img.argb.len());
            }
        }
        self.total_bytes += new_bytes;
        self.entries.insert(key, value);
        self.order.push_back(key);
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(crate) fn total_bytes(&self) -> usize {
        self.total_bytes
    }
}

static CONFIG: OnceLock<XCursorConfig> = OnceLock::new();
static CACHE: OnceLock<Mutex<BoundedXCursorCache>> = OnceLock::new();

fn config() -> &'static XCursorConfig {
    CONFIG.get_or_init(|| {
        let base_size = rune_core::env::var("XCURSOR_SIZE")
            .and_then(|s| s.parse::<u32>().ok())
            .filter(|&n| n > 0)
            .unwrap_or(24);
        let theme = rune_core::env::var("XCURSOR_THEME")
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| String::from("default"));

        let mut roots = Vec::new();
        if let Some(path) = rune_core::env::var("XCURSOR_PATH") {
            roots.extend(path.split(':').filter(|s| !s.is_empty()).map(PathBuf::from));
        }
        if let Some(home) = rune_core::env::var("HOME") {
            roots.push(PathBuf::from(&home).join(".icons"));
            roots.push(PathBuf::from(&home).join(".local/share/icons"));
        }
        roots.push(PathBuf::from("/usr/share/icons"));
        roots.push(PathBuf::from("/usr/local/share/icons"));

        let themes = [theme.as_str(), "default", "Adwaita", "DMZ-White"];
        let mut cursor_dirs = Vec::new();
        for dir in &roots {
            for th in themes {
                let candidate = dir.join(th).join("cursors");
                if candidate.is_dir() && !cursor_dirs.contains(&candidate) {
                    cursor_dirs.push(candidate);
                }
            }
        }
        XCursorConfig { base_size, cursor_dirs }
    })
}

/// Candidate XCursor filenames for a [`CursorIcon`] (CSS name + common legacy aliases).
pub(crate) fn xcursor_names(icon: CursorIcon) -> [&'static str; 3] {
    match icon {
        CursorIcon::Default => ["default", "left_ptr", "arrow"],
        CursorIcon::Pointer => ["pointer", "hand2", "hand1"],
        CursorIcon::Text => ["text", "xterm", "ibeam"],
        CursorIcon::Wait => ["wait", "watch", "left_ptr"],
        CursorIcon::Progress => ["progress", "left_ptr_watch", "watch"],
        CursorIcon::Crosshair => ["crosshair", "cross", "tcross"],
        CursorIcon::Move => ["move", "fleur", "left_ptr"],
        CursorIcon::Grab => ["grab", "openhand", "hand2"],
        CursorIcon::Grabbing => ["grabbing", "closedhand", "fleur"],
        CursorIcon::NotAllowed | CursorIcon::NoDrop => ["not-allowed", "no-drop", "crossed_circle"],
        CursorIcon::EwResize | CursorIcon::ColResize => {
            ["ew-resize", "col-resize", "sb_h_double_arrow"]
        }
        CursorIcon::NsResize | CursorIcon::RowResize => {
            ["ns-resize", "row-resize", "sb_v_double_arrow"]
        }
        CursorIcon::NwseResize | CursorIcon::NwResize | CursorIcon::SeResize => {
            ["nwse-resize", "nw-resize", "top_left_corner"]
        }
        CursorIcon::NeswResize | CursorIcon::NeResize | CursorIcon::SwResize => {
            ["nesw-resize", "ne-resize", "top_right_corner"]
        }
        CursorIcon::NResize => ["n-resize", "top_side", "sb_v_double_arrow"],
        CursorIcon::SResize => ["s-resize", "bottom_side", "sb_v_double_arrow"],
        CursorIcon::EResize => ["e-resize", "right_side", "sb_h_double_arrow"],
        CursorIcon::WResize => ["w-resize", "left_side", "sb_h_double_arrow"],
        _ => [icon.name(), "default", "left_ptr"],
    }
}

/// Parses an XCursor binary file and picks the image chunk closest to `target_size`.
pub(crate) fn parse_xcursor(bytes: &[u8], target_size: u32) -> Option<XCursorImage> {
    const IMAGE_TYPE: u32 = 0xfffd_0002;
    if bytes.len() < 16 || &bytes[0..4] != b"Xcur" {
        return None;
    }
    let header_len = u32::from_le_bytes(bytes[4..8].try_into().ok()?) as usize;
    let ntoc = u32::from_le_bytes(bytes[12..16].try_into().ok()?) as usize;
    if header_len < 16 || header_len.saturating_add(ntoc.saturating_mul(12)) > bytes.len() {
        return None;
    }

    let mut best_pos = None;
    let mut best_diff = u32::MAX;
    for i in 0..ntoc {
        let off = header_len + i * 12;
        let kind = u32::from_le_bytes(bytes[off..off + 4].try_into().ok()?);
        if kind != IMAGE_TYPE {
            continue;
        }
        let subtype = u32::from_le_bytes(bytes[off + 4..off + 8].try_into().ok()?);
        let pos = u32::from_le_bytes(bytes[off + 8..off + 12].try_into().ok()?) as usize;
        let diff = subtype.abs_diff(target_size);
        if diff < best_diff {
            best_diff = diff;
            best_pos = Some(pos);
        }
    }

    let pos = best_pos?;
    if pos.checked_add(36)? > bytes.len() {
        return None;
    }
    let w = u32::from_le_bytes(bytes[pos + 16..pos + 20].try_into().ok()?);
    let h = u32::from_le_bytes(bytes[pos + 20..pos + 24].try_into().ok()?);
    let xhot = u32::from_le_bytes(bytes[pos + 24..pos + 28].try_into().ok()?);
    let yhot = u32::from_le_bytes(bytes[pos + 28..pos + 32].try_into().ok()?);
    if w == 0 || h == 0 || w > 1024 || h > 1024 || xhot >= w || yhot >= h {
        return None;
    }
    let pixel_bytes = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
    let pixel_start = pos + 36;
    let pixel_end = pixel_start.checked_add(pixel_bytes)?;
    if pixel_end > bytes.len() {
        return None;
    }
    Some(XCursorImage {
        width: w as i32,
        height: h as i32,
        xhot: xhot as i32,
        yhot: yhot as i32,
        argb: bytes[pixel_start..pixel_end].to_vec(),
    })
}

fn read_bounded_xcursor_file(path: &Path) -> Option<Vec<u8>> {
    let file = File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_XCURSOR_FILE_BYTES + 1).read_to_end(&mut bytes).ok()?;
    if (bytes.len() as u64) > MAX_XCURSOR_FILE_BYTES {
        return None;
    }
    Some(bytes)
}

/// Loads (and caches per `(icon, target_size)`) a themed XCursor bitmap at `scale`.
pub(crate) fn load_xcursor_icon(icon: CursorIcon, scale: i32) -> Option<Arc<XCursorImage>> {
    let cfg = config();
    let target = cfg.base_size.saturating_mul(scale.max(1) as u32);
    let cache = CACHE.get_or_init(|| {
        Mutex::new(BoundedXCursorCache::new(MAX_CACHE_ENTRIES, MAX_CACHE_BYTES))
    });
    if let Some(hit) = cache.lock().unwrap_or_else(|e| e.into_inner()).get(&(icon, target)) {
        return hit.clone();
    }

    let loaded = load_uncached(cfg, icon, target).map(Arc::new);
    cache.lock().unwrap_or_else(|e| e.into_inner()).insert((icon, target), loaded.clone());
    loaded
}

fn load_uncached(cfg: &XCursorConfig, icon: CursorIcon, target: u32) -> Option<XCursorImage> {
    let names = xcursor_names(icon);
    for cursors_dir in &cfg.cursor_dirs {
        for name in names {
            if let Some(bytes) = read_bounded_xcursor_file(&cursors_dir.join(name))
                && let Some(img) = parse_xcursor(&bytes, target)
            {
                return Some(img);
            }
        }
    }
    None
}