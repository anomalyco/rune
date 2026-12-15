//! The pointer's shape over an element.

use std::num::NonZeroU64;
use std::sync::{Arc, LazyLock, Mutex};

use rune_core::fx::FxHashMap;

pub(crate) mod image;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub(crate) mod os;
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) mod web;

/// The pointer's shape over an element (CSS `cursor`). Elements without one inherit their
/// nearest ancestor's; text fields default to [`Cursor::Text`], everything else to the arrow.
///
/// Platform mapping for the one-way resize, alias, copy, wait, and all-scroll variants:
///
/// | Variant | Web (CSS) | macOS (AppKit) | Windows | Linux X11 (`cursor-icon`) | Linux Wayland (`wp-cursor-shape-v1`) |
/// |---|---|---|---|---|---|
/// | [`Cursor::ResizeN`] | `n-resize` | `+[NSCursor resizeUpCursor]` | `IDC_SIZENS` (two-way; no one-way system cursor, matching Chrome) | `n-resize` (alt `top_side`) | `Shape::NResize` (`n-resize` / `top_side` theme fallback) |
/// | [`Cursor::ResizeE`] | `e-resize` | `+[NSCursor resizeRightCursor]` | `IDC_SIZEWE` (two-way; no one-way system cursor, matching Chrome) | `e-resize` (alt `right_side`) | `Shape::EResize` (`e-resize` / `right_side` theme fallback) |
/// | [`Cursor::ResizeS`] | `s-resize` | `+[NSCursor resizeDownCursor]` | `IDC_SIZENS` (two-way; no one-way system cursor, matching Chrome) | `s-resize` (alt `bottom_side`) | `Shape::SResize` (`s-resize` / `bottom_side` theme fallback) |
/// | [`Cursor::ResizeW`] | `w-resize` | `+[NSCursor resizeLeftCursor]` | `IDC_SIZEWE` (two-way; no one-way system cursor, matching Chrome) | `w-resize` (alt `left_side`) | `Shape::WResize` (`w-resize` / `left_side` theme fallback) |
/// | [`Cursor::Alias`] | `alias` | `+[NSCursor dragLinkCursor]` | Chromium's `aliasb.cur` bitmap (no system cursor; winit falls back to `IDC_ARROW`) | `alias` (alt `link`) | `Shape::Alias` (`alias` / `link` theme fallback) |
/// | [`Cursor::Copy`] | `copy` | `+[NSCursor dragCopyCursor]` | Chromium's `copy.cur` bitmap (no system cursor; winit falls back to `IDC_ARROW`) | `copy` | `Shape::Copy` (`copy` theme fallback) |
/// | [`Cursor::AllScroll`] | `all-scroll` | WebKit `move` cursor (matching Chrome, Safari, and winit) | `IDC_SIZEALL` (matching Chrome and winit) | `all-scroll` (alt `fleur` / `size_all`) | `Shape::AllScroll` (`all-scroll` theme fallback) |
/// | [`Cursor::Wait`] | `wait` | `busyButClickableCursor` (matching Chrome, Safari, and winit; arrow fallback) | `IDC_WAIT` | `wait` (alt `watch`) | `Shape::Wait` (`wait` / `watch` theme fallback) |
///
/// A macOS overlay is rarely the key window, so it sets its cursor directly while the pointer
/// is over its hit area. macOS honours that only while the overlay's app is frontmost, unless
/// `rune` is built with the `macos-background-cursor` feature. That feature uses a private
/// WindowServer property (`SetsCursorInBackground`), so App Store review may reject the app.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum Cursor {
    #[default]
    Default,
    Pointer,
    Text,
    /// An open hand (CSS `grab`), over something a drag moves. Windows has no such system
    /// cursor, so there it draws Chromium's.
    Grab,
    /// A closed hand (CSS `grabbing`), while the drag holds it. Chromium's on Windows, as for
    /// [`Cursor::Grab`].
    Grabbing,
    NotAllowed,
    Move,
    /// Omnidirectional pan/scroll cursor (CSS `all-scroll`), indicating the area can be scrolled
    /// in any direction. Linux Wayland/X11 and the web use `all-scroll`, Windows shows
    /// `IDC_SIZEALL`, and macOS shows the system's four-way move cursor (matching Chrome, Safari,
    /// and winit).
    ///
    /// ```
    /// # use rune::{Cursor, el};
    /// # let _ =
    /// el().size(120.0, 120.0).hit().cursor(Cursor::AllScroll)
    /// # ;
    /// ```
    AllScroll,
    ResizeColumn,
    ResizeRow,
    /// Horizontal bidirectional resize (CSS `ew-resize`), for left and right frame edges.
    ///
    /// ```
    /// # use rune::{Cursor, el};
    /// # let _ =
    /// el().size(8.0, 120.0).hit().cursor(Cursor::ResizeEw)
    /// # ;
    /// ```
    ResizeEw,
    /// Vertical bidirectional resize (CSS `ns-resize`), for top and bottom frame edges.
    ///
    /// ```
    /// # use rune::{Cursor, el};
    /// # let _ =
    /// el().size(120.0, 8.0).hit().cursor(Cursor::ResizeNs)
    /// # ;
    /// ```
    ResizeNs,
    /// Diagonal resize from north-west to south-east (CSS `nwse-resize`), for top-left and
    /// bottom-right corners.
    ///
    /// ```
    /// # use rune::{Cursor, el};
    /// # let _ =
    /// el().size(12.0, 12.0).hit().cursor(Cursor::ResizeNwse)
    /// # ;
    /// ```
    ResizeNwse,
    /// Diagonal resize from north-east to south-west (CSS `nesw-resize`), for top-right and
    /// bottom-left corners.
    ///
    /// ```
    /// # use rune::{Cursor, el};
    /// # let _ =
    /// el().size(12.0, 12.0).hit().cursor(Cursor::ResizeNesw)
    /// # ;
    /// ```
    ResizeNesw,
    /// One-way upward resize (CSS `n-resize`), for a horizontal edge at its lower limit that can
    /// only move north. Shows AppKit's `resizeUpCursor` on macOS, `n-resize`/`top_side` on Linux
    /// and the web, and Windows's two-way vertical `IDC_SIZENS` (Windows has no one-way resize
    /// cursor, matching Chrome).
    ///
    /// ```
    /// # use rune::{Cursor, el};
    /// # let _ =
    /// el().size(120.0, 8.0).hit().cursor(Cursor::ResizeN)
    /// # ;
    /// ```
    ResizeN,
    /// One-way rightward resize (CSS `e-resize`), for a vertical edge at its left limit that can
    /// only move east. Shows AppKit's `resizeRightCursor` on macOS, `e-resize`/`right_side` on
    /// Linux and the web, and Windows's two-way horizontal `IDC_SIZEWE` (matching Chrome).
    ///
    /// ```
    /// # use rune::{Cursor, el};
    /// # let _ =
    /// el().size(8.0, 120.0).hit().cursor(Cursor::ResizeE)
    /// # ;
    /// ```
    ResizeE,
    /// One-way downward resize (CSS `s-resize`), for a horizontal edge at its upper limit that can
    /// only move south. Shows AppKit's `resizeDownCursor` on macOS, `s-resize`/`bottom_side` on
    /// Linux and the web, and Windows's two-way vertical `IDC_SIZENS` (matching Chrome).
    ///
    /// ```
    /// # use rune::{Cursor, el};
    /// # let _ =
    /// el().size(120.0, 8.0).hit().cursor(Cursor::ResizeS)
    /// # ;
    /// ```
    ResizeS,
    /// One-way leftward resize (CSS `w-resize`), for a vertical edge at its right limit that can
    /// only move west. Shows AppKit's `resizeLeftCursor` on macOS, `w-resize`/`left_side` on
    /// Linux and the web, and Windows's two-way horizontal `IDC_SIZEWE` (matching Chrome).
    ///
    /// ```
    /// # use rune::{Cursor, el};
    /// # let _ =
    /// el().size(8.0, 120.0).hit().cursor(Cursor::ResizeW)
    /// # ;
    /// ```
    ResizeW,
    /// An alias or shortcut will be created (CSS `alias`). Shows AppKit's `dragLinkCursor` on
    /// macOS, `alias`/`link` on Linux and the web, and Chromium's Windows `alias` bitmap on
    /// Windows (Windows has no system alias cursor).
    ///
    /// ```
    /// # use rune::{Cursor, el};
    /// # let _ =
    /// el().size(80.0, 28.0).hit().cursor(Cursor::Alias)
    /// # ;
    /// ```
    Alias,
    /// Something is to be copied (CSS `copy`). Shows AppKit's `dragCopyCursor` on macOS, `copy`
    /// on Linux and the web, and Chromium's Windows `copy` bitmap on Windows (Windows has no
    /// system copy cursor).
    ///
    /// ```
    /// # use rune::{Cursor, el};
    /// # let _ =
    /// el().size(80.0, 28.0).hit().cursor(Cursor::Copy)
    /// # ;
    /// ```
    Copy,
    /// A precise-selection cross (CSS `crosshair`), for picking a point or dragging out a rect.
    Crosshair,
    /// A thick white plus (CSS `cell`), over a spreadsheet's cells. Windows has no such system
    /// cursor, so there it draws Chromium's.
    Cell,
    /// The system's magnifier with a plus (CSS `zoom-in`), at the size of every other system
    /// cursor: over a picture that opens larger. Windows has no such system cursor, so there it
    /// draws Chromium's.
    ZoomIn,
    /// The magnifier with a minus (CSS `zoom-out`). Chromium's on Windows, as for
    /// [`Cursor::ZoomIn`].
    ZoomOut,
    /// The arrow with a question mark (CSS `help`): over something that explains itself when
    /// the pointer rests on it.
    Help,
    /// The arrow with a busy mark (CSS `progress`): work is under way and the app still takes
    /// input.
    Progress,
    /// A blocking busy cursor (CSS `wait`), showing that the app or region is busy and not taking
    /// input. Windows shows `IDC_WAIT`, Linux Wayland/X11 and the web use `wait` (`watch`), and
    /// macOS uses AppKit's `busyButClickableCursor` (matching Chrome, Safari, and winit).
    ///
    /// ```
    /// # use rune::{Cursor, el};
    /// # let _ =
    /// el().size(120.0, 120.0).hit().cursor(Cursor::Wait)
    /// # ;
    /// ```
    Wait,
    /// No OS cursor (CSS `none`), for views that draw their own. It shows again as soon as the
    /// pointer leaves the element or the window, the element goes away, or the host loses the
    /// pointer: a window losing focus, an overlay hiding.
    Hidden,
    /// An app's own image (CSS `url()`), such as a pencil or dynamic brush over a canvas. The OS
    /// draws it, so it keeps up with the pointer and shows right to the window's edge. It comes
    /// and goes like any other cursor. If its PNG doesn't decode or its runtime RGBA buffer was
    /// evicted, the arrow shows instead, and that's logged once.
    Image(CursorImage),
}

impl Cursor {
    /// The CSS name of this shape (`default`, `pointer`, `col-resize`, ...), which the tree dump
    /// (`--tree`) writes: `none` for [`Cursor::Hidden`] and `image` for an app's own picture.
    #[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))]
    pub(crate) fn css_name(self) -> &'static str {
        match self {
            Cursor::Default => "default",
            Cursor::Pointer => "pointer",
            Cursor::Text => "text",
            Cursor::Grab => "grab",
            Cursor::Grabbing => "grabbing",
            Cursor::NotAllowed => "not-allowed",
            Cursor::Move => "move",
            Cursor::AllScroll => "all-scroll",
            Cursor::ResizeColumn => "col-resize",
            Cursor::ResizeRow => "row-resize",
            Cursor::ResizeEw => "ew-resize",
            Cursor::ResizeNs => "ns-resize",
            Cursor::ResizeNwse => "nwse-resize",
            Cursor::ResizeNesw => "nesw-resize",
            Cursor::ResizeN => "n-resize",
            Cursor::ResizeE => "e-resize",
            Cursor::ResizeS => "s-resize",
            Cursor::ResizeW => "w-resize",
            Cursor::Alias => "alias",
            Cursor::Copy => "copy",
            Cursor::Crosshair => "crosshair",
            Cursor::Cell => "cell",
            Cursor::ZoomIn => "zoom-in",
            Cursor::ZoomOut => "zoom-out",
            Cursor::Help => "help",
            Cursor::Progress => "progress",
            Cursor::Wait => "wait",
            Cursor::Hidden => "none",
            Cursor::Image(_) => "image",
        }
    }
}

/// The picture for [`Cursor::Image`]: either a static PNG drawn at 2x ([`CursorImage::png`]) or
/// straight-alpha RGBA8 pixels created at run time ([`CursorImage::rgba`]).
///
/// ```
/// # use rune::{Cursor, CursorImage, el};
/// # const PENCIL_PNG: &[u8] = &[];
/// # let canvas = el();
/// const PENCIL: CursorImage = CursorImage::png(PENCIL_PNG, [2.0, 30.0]); // e.g. include_bytes!("pencil.png")
/// # let _ =
/// canvas.cursor(Cursor::Image(PENCIL))
/// # ;
/// ```
///
/// Two PNG images are the same cursor when they have the same bytes and hot spot. Comparing one
/// image with itself checks only the address, so it costs nothing per frame; a `const` may be
/// copied to another address at each use, which then compares the bytes. Runtime RGBA cursors
/// deduplicate by 128-bit BLAKE3 content hash inside a bounded process-wide LRU pool (64 entries,
/// 8 MiB), so rebuilding identical pixels across frames reuses the same handle and OS cursor. Each
/// image is decoded once and its OS cursor kept, up to 32 of them; a side may be up to 256 px.
#[derive(Clone, Copy)]
pub struct CursorImage {
    source: CursorSource,
}

/// Backing payload for [`CursorImage`], kept `Copy` and `<= 32` bytes so [`Cursor`] and
/// `Option<Cursor>` stay `<= 32` bytes (`Handlers <= 128` bytes, `Cell<Option<Cursor>>` on macOS).
#[derive(Clone, Copy)]
pub(crate) enum CursorSource {
    Png {
        bytes: &'static [u8],
        hot_pt: [f32; 2],
        /// Resampled to the OS cursor's scale pixel for pixel, for a 1-bit cursor drawn on a grid.
        crisp: bool,
    },
    Rgba {
        id: NonZeroU64,
        hash: u64,
        hot_px: [u16; 2],
        scale_bits: u32,
    },
}

const _: () = assert!(std::mem::size_of::<CursorImage>() <= 32);
const _: () = assert!(std::mem::size_of::<Cursor>() <= 32);
const _: () = assert!(std::mem::size_of::<Option<Cursor>>() <= 32);

/// The largest side a cursor image may have, in pixels.
pub(crate) const MAX_SIDE: u32 = 256;
/// Maximum distinct runtime RGBA cursor buffers retained in the process-wide LRU pool.
pub(crate) const RGBA_POOL_MAX_ENTRIES: usize = 64;
/// Maximum combined RGBA bytes retained in the process-wide LRU pool (8 MiB).
pub(crate) const RGBA_POOL_MAX_BYTES: usize = 8 << 20;

/// Rust-heap breakdown gauge tracking pixel buffers retained in [`RGBA_POOL`].
pub(crate) static RGBA_POOL_GAUGE: procwatch::Gauge =
    procwatch::Gauge::heap("rune.input.cursor_rgba");

/// Interned straight-alpha RGBA8 pixel buffer looked up from [`RGBA_POOL`].
pub(crate) struct RgbaBuffer {
    pub width: u32,
    pub height: u32,
    pub rgba: Arc<[u8]>,
}

struct PoolEntry {
    content_hash: u128,
    width: u32,
    height: u32,
    rgba: Arc<[u8]>,
    last_used: u64,
}

/// Process-wide content-addressed LRU pool backing [`CursorImage::rgba`].
pub(crate) struct RgbaCursorPool {
    by_id: FxHashMap<NonZeroU64, PoolEntry>,
    by_hash: FxHashMap<u128, NonZeroU64>,
    bytes: usize,
    next_id: u64,
    clock: u64,
    max_entries: usize,
    max_bytes: usize,
}

impl RgbaCursorPool {
    pub(crate) fn new() -> Self {
        Self::with_limits(RGBA_POOL_MAX_ENTRIES, RGBA_POOL_MAX_BYTES)
    }

    pub(crate) fn with_limits(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            by_id: FxHashMap::default(),
            by_hash: FxHashMap::default(),
            bytes: 0,
            next_id: 1,
            clock: 0,
            max_entries,
            max_bytes,
        }
    }

    fn tick(&mut self) -> u64 {
        self.clock = self.clock.wrapping_add(1);
        self.clock
    }

    fn alloc_id(&mut self) -> NonZeroU64 {
        let id = NonZeroU64::new(self.next_id).unwrap_or(NonZeroU64::MIN);
        self.next_id = id.get().wrapping_add(1);
        if self.next_id == 0 {
            self.next_id = 1;
        }
        id
    }

    /// Interns `(width, height, rgba)` by its 128-bit BLAKE3 content hash, refreshing LRU recency
    /// on hit and evicting least-recently-used entries once entry or byte budgets are exceeded.
    pub(crate) fn intern(
        &mut self,
        width: u32,
        height: u32,
        rgba: &[u8],
        content_hash: u128,
    ) -> NonZeroU64 {
        let now = self.tick();
        if let Some(&id) = self.by_hash.get(&content_hash)
            && let Some(entry) = self.by_id.get_mut(&id)
            && entry.width == width
            && entry.height == height
            && entry.rgba.as_ref() == rgba
        {
            entry.last_used = now;
            return id;
        }

        let id = self.alloc_id();
        let buf: Arc<[u8]> = Arc::from(rgba);
        self.bytes += buf.len();
        self.by_id.insert(
            id,
            PoolEntry {
                content_hash,
                width,
                height,
                rgba: buf,
                last_used: now,
            },
        );
        self.by_hash.insert(content_hash, id);
        self.evict_excess(id);
        id
    }

    /// Looks up an interned buffer by `id` and refreshes its LRU recency so active cursors stay
    /// resident while decoded.
    pub(crate) fn lookup(&mut self, id: NonZeroU64) -> Option<RgbaBuffer> {
        let now = self.tick();
        let entry = self.by_id.get_mut(&id)?;
        entry.last_used = now;
        Some(RgbaBuffer {
            width: entry.width,
            height: entry.height,
            rgba: Arc::clone(&entry.rgba),
        })
    }

    fn evict_excess(&mut self, keep_id: NonZeroU64) {
        while self.by_id.len() > 1
            && (self.by_id.len() > self.max_entries || self.bytes > self.max_bytes)
        {
            let Some((&victim_id, _)) = self
                .by_id
                .iter()
                .filter(|&(&id, _)| id != keep_id)
                .min_by_key(|(_, entry)| entry.last_used)
            else {
                break;
            };
            if let Some(evicted) = self.by_id.remove(&victim_id) {
                self.bytes -= evicted.rgba.len();
                if self.by_hash.get(&evicted.content_hash) == Some(&victim_id) {
                    self.by_hash.remove(&evicted.content_hash);
                }
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.by_id.len()
    }

    #[cfg(test)]
    pub(crate) fn bytes(&self) -> usize {
        self.bytes
    }
}

static RGBA_POOL: LazyLock<Mutex<RgbaCursorPool>> =
    LazyLock::new(|| Mutex::new(RgbaCursorPool::new()));

pub(crate) fn hash_rgba_content(width: u32, height: u32, rgba: &[u8]) -> (u128, u64) {
    let mut hasher = rune_core::blake3::Hasher::new();
    hasher.update(&width.to_le_bytes());
    hasher.update(&height.to_le_bytes());
    hasher.update(rgba);
    let digest = hasher.finalize();
    let bytes = digest.as_bytes();
    let mut h128 = [0u8; 16];
    h128.copy_from_slice(&bytes[..16]);
    let mut h64 = [0u8; 8];
    h64.copy_from_slice(&bytes[..8]);
    (u128::from_le_bytes(h128), u64::from_le_bytes(h64))
}

fn intern_rgba(width: u32, height: u32, rgba: &[u8]) -> (NonZeroU64, u64) {
    let (content_hash, short_hash) = hash_rgba_content(width, height, rgba);
    let mut pool = crate::sync::lock_unpoisoned(&RGBA_POOL);
    let id = pool.intern(width, height, rgba, content_hash);
    RGBA_POOL_GAUGE.set(pool.bytes);
    (id, short_hash)
}

pub(crate) fn lookup_rgba(id: NonZeroU64) -> Option<RgbaBuffer> {
    let mut pool = crate::sync::lock_unpoisoned(&RGBA_POOL);
    pool.lookup(id)
}

const fn png_crisp(bytes: &'static [u8], hot_pt: [f32; 2]) -> CursorImage {
    CursorImage { source: CursorSource::Png { bytes, hot_pt, crisp: true } }
}

/// [`Cursor::Cell`] where the OS has none: Chromium's Windows `cell` cursor, each pixel of its
/// 32 px bitmap doubled.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const CELL: CursorImage = png_crisp(include_bytes!("cursor/cell.png"), [7.0, 7.0]);

/// The picture Windows shows for `c` where it has no system cursor of its own: Chromium's Windows
/// cursors (`ui/resources/cursors/*.cur`), each pixel of their 32 px bitmaps doubled, with their
/// hot spots. winit's stand-ins there are the four-way move arrows for both hands and the plain
/// arrow for `Cell`, `Alias`, `Copy`, and both magnifiers. (Chromium's `col-resize` and
/// `row-resize` invert the screen under them, which a colour cursor can't, and one-way resizes
/// stay Windows's two-way arrows as Chrome shows them.)
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn windows_image(c: Cursor) -> Option<CursorImage> {
    match c {
        Cursor::Alias => Some(png_crisp(include_bytes!("cursor/alias.png"), [7.0, 4.0])),
        Cursor::Copy => Some(png_crisp(include_bytes!("cursor/copy.png"), [7.0, 4.0])),
        Cursor::Cell => Some(CELL),
        Cursor::Grab => Some(png_crisp(include_bytes!("cursor/grab.png"), [13.0, 13.0])),
        Cursor::Grabbing => Some(png_crisp(include_bytes!("cursor/grabbing.png"), [13.0, 13.0])),
        Cursor::ZoomIn => Some(png_crisp(include_bytes!("cursor/zoom_in.png"), [6.0, 6.0])),
        Cursor::ZoomOut => Some(png_crisp(include_bytes!("cursor/zoom_out.png"), [6.0, 6.0])),
        _ => None,
    }
}

/// The pan cursor a middle-click autoscroll shows (`runtime/input/autoscroll.rs`): Chromium's
/// Windows `pan_*` cursors, each pixel of their 32 px bitmaps doubled, which Blink picks the way
/// this does: while it scrolls, an arrow the way it goes; at rest, a mark of the axes
/// (horizontal, vertical) it can scroll on.
pub(crate) fn pan(axes: (bool, bool), velocity: (f32, f32)) -> CursorImage {
    let pan = |bytes: &'static [u8]| png_crisp(bytes, [16.0, 16.0]);
    let (east, west, south, north) = (velocity.0 > 0.0, velocity.0 < 0.0, velocity.1 > 0.0, velocity.1 < 0.0);
    match (north, south, east, west) {
        (true, _, true, _) => pan(include_bytes!("cursor/pan_north_east.png")),
        (true, _, _, true) => pan(include_bytes!("cursor/pan_north_west.png")),
        (true, ..) => pan(include_bytes!("cursor/pan_north.png")),
        (_, true, true, _) => pan(include_bytes!("cursor/pan_south_east.png")),
        (_, true, _, true) => pan(include_bytes!("cursor/pan_south_west.png")),
        (_, true, ..) => pan(include_bytes!("cursor/pan_south.png")),
        (_, _, true, _) => pan(include_bytes!("cursor/pan_east.png")),
        (_, _, _, true) => pan(include_bytes!("cursor/pan_west.png")),
        _ => match axes {
            (true, false) => pan(include_bytes!("cursor/pan_middle_horizontal.png")),
            (false, true) => pan(include_bytes!("cursor/pan_middle_vertical.png")),
            _ => pan(include_bytes!("cursor/pan_middle.png")),
        },
    }
}

impl CursorImage {
    /// A PNG drawn at 2x, with its hot spot in points from the top-left.
    pub const fn png(bytes: &'static [u8], hot: [f32; 2]) -> Self {
        CursorImage { source: CursorSource::Png { bytes, hot_pt: hot, crisp: false } }
    }

    /// Straight-alpha RGBA8 pixels created at run time, with dimensions in pixels (`1..=256`),
    /// hot spot in pixels from the top-left (clamped into `[0..width, 0..height)`), and the
    /// bitmap's own `scale` in pixels per point (for example `2.0` for a 2x cursor).
    ///
    /// Returns `None` if `width` or `height` is outside `1..=256`, `rgba.len()` does not match
    /// `width * height * 4`, or `scale` is not finite and positive.
    ///
    /// Identical pixel buffers are interned by 128-bit BLAKE3 content hash inside a bounded
    /// process-wide LRU pool (64 entries, 8 MiB), so repeated shapes across frames reuse the
    /// same handle and OS cursor without recreating handles.
    ///
    /// ```
    /// # use rune::{Cursor, CursorImage, el};
    /// let pixels = vec![255u8; 32 * 32 * 4];
    /// if let Some(brush) = CursorImage::rgba(32, 32, &pixels, [16, 16], 2.0) {
    ///     let _ = el().size(120.0, 120.0).cursor(Cursor::Image(brush));
    /// }
    /// ```
    pub fn rgba(width: u32, height: u32, rgba: &[u8], hot: [u32; 2], scale: f32) -> Option<Self> {
        if width == 0 || height == 0 || width > MAX_SIDE || height > MAX_SIDE {
            return None;
        }
        if !scale.is_finite() || scale <= 0.0 {
            return None;
        }
        let expected = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
        if rgba.len() != expected {
            return None;
        }
        let hot_px = [hot[0].min(width - 1) as u16, hot[1].min(height - 1) as u16];
        let (id, hash) = intern_rgba(width, height, rgba);
        Some(CursorImage {
            source: CursorSource::Rgba { id, hash, hot_px, scale_bits: scale.to_bits() },
        })
    }

    pub(crate) fn source(self) -> CursorSource {
        self.source
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn diagnostic_len(self) -> usize {
        match self.source {
            CursorSource::Png { bytes, .. } => bytes.len(),
            CursorSource::Rgba { .. } => 0,
        }
    }
}

impl PartialEq for CursorImage {
    fn eq(&self, other: &Self) -> bool {
        match (self.source, other.source) {
            (
                CursorSource::Png { bytes: a, hot_pt: ha, crisp: ca },
                CursorSource::Png { bytes: b, hot_pt: hb, crisp: cb },
            ) => {
                ha.map(f32::to_bits) == hb.map(f32::to_bits)
                    && ca == cb
                    && (std::ptr::eq(a, b) || a == b)
            }
            (
                CursorSource::Rgba { id: ia, hash: ha, hot_px: pa, scale_bits: sa },
                CursorSource::Rgba { id: ib, hash: hb, hot_px: pb, scale_bits: sb },
            ) => ia == ib && ha == hb && pa == pb && sa == sb,
            _ => false,
        }
    }
}

impl Eq for CursorImage {}

impl std::hash::Hash for CursorImage {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        match self.source {
            CursorSource::Png { bytes, hot_pt, crisp } => {
                0u8.hash(state);
                (bytes.len(), hot_pt.map(f32::to_bits), crisp).hash(state);
            }
            CursorSource::Rgba { id, hash, hot_px, scale_bits } => {
                1u8.hash(state);
                (id, hash, hot_px, scale_bits).hash(state);
            }
        }
    }
}

impl std::fmt::Debug for CursorImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.source {
            CursorSource::Png { bytes, hot_pt, .. } => f
                .debug_struct("CursorImage")
                .field("png_bytes", &bytes.len())
                .field("hot", &hot_pt)
                .finish(),
            CursorSource::Rgba { id, hot_px, scale_bits, .. } => f
                .debug_struct("CursorImage")
                .field("rgba_id", &id.get())
                .field("hot_px", &hot_px)
                .field("scale", &f32::from_bits(scale_bits))
                .finish(),
        }
    }
}

/// Which AppKit cursor backs each [`Cursor`] variant, kept cross-platform so adding a new
/// [`Cursor`] variant fails to compile until its macOS mapping is explicit.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MacCursor {
    Arrow,
    PointingHand,
    IBeam,
    OpenHand,
    ClosedHand,
    NotAllowed,
    ResizeLeftRight,
    ResizeUpDown,
    ResizeEw,
    ResizeNs,
    ResizeNwse,
    ResizeNesw,
    ResizeN,
    ResizeE,
    ResizeS,
    ResizeW,
    Alias,
    Copy,
    Crosshair,
    ZoomIn,
    ZoomOut,
    Help,
    Progress,
    Wait,
    Transparent,
    MoveImage,
    CellImage,
    Custom(CursorImage),
}

#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) fn mac_cursor(cursor: Cursor) -> MacCursor {
    match cursor {
        Cursor::Default => MacCursor::Arrow,
        Cursor::Pointer => MacCursor::PointingHand,
        Cursor::Text => MacCursor::IBeam,
        Cursor::Grab => MacCursor::OpenHand,
        Cursor::Grabbing => MacCursor::ClosedHand,
        Cursor::NotAllowed => MacCursor::NotAllowed,
        Cursor::ResizeColumn => MacCursor::ResizeLeftRight,
        Cursor::ResizeRow => MacCursor::ResizeUpDown,
        Cursor::ResizeEw => MacCursor::ResizeEw,
        Cursor::ResizeNs => MacCursor::ResizeNs,
        Cursor::ResizeNwse => MacCursor::ResizeNwse,
        Cursor::ResizeNesw => MacCursor::ResizeNesw,
        Cursor::ResizeN => MacCursor::ResizeN,
        Cursor::ResizeE => MacCursor::ResizeE,
        Cursor::ResizeS => MacCursor::ResizeS,
        Cursor::ResizeW => MacCursor::ResizeW,
        Cursor::Alias => MacCursor::Alias,
        Cursor::Copy => MacCursor::Copy,
        Cursor::Crosshair => MacCursor::Crosshair,
        Cursor::ZoomIn => MacCursor::ZoomIn,
        Cursor::ZoomOut => MacCursor::ZoomOut,
        Cursor::Help => MacCursor::Help,
        Cursor::Progress => MacCursor::Progress,
        Cursor::Wait => MacCursor::Wait,
        Cursor::Hidden => MacCursor::Transparent,
        Cursor::Move | Cursor::AllScroll => MacCursor::MoveImage,
        Cursor::Cell => MacCursor::CellImage,
        Cursor::Image(image) => MacCursor::Custom(image),
    }
}
