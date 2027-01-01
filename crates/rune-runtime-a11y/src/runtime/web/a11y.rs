//! Hidden semantic DOM mirror for the browser shell: landmarks, headings, text runs with inline
//! links, links, images and buttons positioned over the canvas so assistive tech, the keyboard
//! and browser Find-in-page see the scene. In a page (`App::web_document`) the rects are in
//! document coordinates and the mirror carries the page's scroll, selection and anchors.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
use rune_json::Value;

#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
use super::*;
#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[allow(unused_imports)]
use crate::runtime::web::ext::*;
#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
use crate::a11y::roles;

#[doc(hidden)] pub mod helpers;
#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub mod actions;
#[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
#[doc(hidden)] pub mod focus;
#[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
#[doc(hidden)] pub mod hook;
#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub mod patch;
#[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
#[doc(hidden)] pub mod schedule;
#[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
#[doc(hidden)] pub mod sync;
#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub mod text;
#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub mod tree;

#[cfg(target_arch = "wasm32")]
#[doc(hidden)] pub use sync::CopyRevision;
#[doc(hidden)] pub use helpers::{anchor_id, is_anchor_id, sanitize_font_family, text_transform_name};
#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub use helpers::clean_slice;
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub use helpers::takes_pointer;

/// Per-frame scroll/commit snapshot used to detect whether scroll or virtual-window movement
/// happened on the current frame rather than comparing against the last flushed mirror.
#[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FrameStamp {
    #[doc(hidden)] pub commits: u64,
    #[doc(hidden)] pub non_virtual_commits: u64,
    scroll_digest: u64,
}

#[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
#[derive(Default)]
#[doc(hidden)] pub struct A11yMirror {
    #[doc(hidden)] pub commits: u64,
    #[doc(hidden)] pub non_virtual_commits: u64,
    #[doc(hidden)] pub nodes_gen: u64,
    live_text_gen: u64,
    live_layout_gen: u64,
    #[doc(hidden)] pub text_fill_gen: u64,
    viewport: (u32, u32),
    #[doc(hidden)] pub zoom: u32,
    env_scale: u32,
    page_offset: u32,
    fit_anchor_offset: u32,
    is_page: bool,
    #[doc(hidden)] pub web_automation: bool,
    web_focus_default: bool,
    labelled_buttons_keep_text: bool,
    #[doc(hidden)] pub has_portal: bool,
    scroll_digest: u64,
    positioned_digest: u64,
    /// Commit/tree stamp for `positioned_nodes` and `loop_nodes` so per-rAF checks stay O(1) when empty.
    positioned_nodes_stamp: Option<(u64, u64, usize)>,
    positioned_nodes: Vec<usize>,
    loop_nodes: Vec<usize>,
    live_spatial_nodes: Vec<usize>,
    live_spatial_digest: u64,
    live_region_nodes: Vec<usize>,
    live_region_digest: u64,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub last_refresh_scanned: usize,
    /// Monotonic counter bumped when a direct spatial scene property (e.g. zero-spring
    /// `live_offset`, `live_rect`, `live_scale`) is touched.
    spatial_rev: u64,
    built_spatial_rev: u64,
    spatial_touch_seq: u64,
    /// Scroll/commit stamp observed on the previous frame (`web_a11y_frame_event`).
    last_frame: Option<FrameStamp>,
    /// Whether motion ran at the last build, and when (clock seconds) it was.
    moving: bool,
    built_at: f64,
    built: bool,
    root_dir: Option<&'static str>,
    root_lang: Option<crate::text::Language>,
    labels_epoch: u64,
    focused_path: String,
    #[doc(hidden)] pub focused_idx: Option<usize>,
    #[doc(hidden)] pub json: String,
    /// `tree_cache` build id last observed by `web_a11y`, kept independent of `patch.synced_build_id`.
    snapshot_build_id: Option<u64>,
    /// Content revision of `tree_cache` last serialized into `json`.
    json_content_id: Option<u64>,
    #[doc(hidden)] pub tree_cache: tree::MirrorTreeCache,
    #[doc(hidden)] pub patch: patch::PatchState,
    #[doc(hidden)] pub patch_json: String,
    /// The focus proxy last sent (`web_a11y_focus`), and the commit, live-text generation, node
    /// generation, text-fill generation, label epoch, focus path, inline-link index, caret
    /// selection digest, and quantized CSS-pixel bounds bits it was read at.
    #[doc(hidden)] pub focus_at: (u64, u64, u64, u64, u64, Option<String>, Option<usize>, u64, [u32; 4]),
    #[doc(hidden)] pub focus_owner: Option<(u64, String, bool)>,
    #[doc(hidden)] pub focus_json: String,
}

#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub struct A11yItem {
    pub kind: &'static str,
    pub path: String,
    /// `[x, y, w, h]` in CSS pixels: viewport points, or document points in a page.
    pub rect: [f32; 4],
    pub font_size: f32,
    pub level: Option<u32>,
    pub expanded: Option<bool>,
    pub text: String,
    pub runs: Vec<A11yRun>,
    /// The HTML element a container stands for (`main`, `nav`, `section`, `ul`, ...).
    pub tag: Option<&'static str>,
    /// The ARIA role it carries (a table's parts: `table`, `row`, `cell`, ...).
    pub role: Option<&'static str>,
    /// The index of the container item it sits in.
    pub parent: Option<usize>,
    /// The element id an anchor link scrolls to (`#key`).
    pub id: Option<String>,
    /// A link's URL.
    pub href: Option<String>,
    /// Text's font, so the browser's Find highlight (and, in a page, its selection) lands on the
    /// drawn glyphs.
    pub font: Option<A11yFont>,
    /// Text the browser selects and copies, in a page: `El::selectable` text, and text outside
    /// anything that takes the pointer (`Runtime::page_text_selects`).
    pub selectable: bool,
    /// What describes it beyond its name (`El::description`, `El::described_by`'s words):
    /// `aria-description`.
    pub description: String,
    /// A control's explicit value (`El::a11y_value`): a combobox's selected option or range text.
    pub value: String,
    /// A control's states: `aria-pressed` on a toggle button, `aria-selected`, `aria-checked`,
    /// and its place in its set (`El::position_in_set`) on a control role (`role`).
    pub pressed: Option<&'static str>,
    pub selected: Option<bool>,
    pub checked: Option<&'static str>,
    pub set: Option<(usize, Option<usize>)>,
    /// Effective live-region politeness (`aria-live`: `"polite"`, `"assertive"` or `"off"`).
    pub live: Option<&'static str>,
    /// Numeric range (`[min, max, value]` -> `aria-valuemin`, `aria-valuemax`, `aria-valuenow`).
    pub range: Option<[f64; 3]>,
    /// Human-readable value (`El::a11y_value` -> `aria-valuetext`).
    pub value_text: String,
    /// Disabled state (`El::disabled` / `El::aria_disabled` -> `aria-disabled="true"`).
    pub disabled: bool,
    /// Opt-in press delivery while `aria-disabled="true"` (`El::aria_disabled_pressable`).
    pub disabled_pressable: bool,
    /// Busy state (`El::busy` -> `aria-busy="true"`).
    pub busy: bool,
    /// App-mode scroll viewport offset `[tx, ty]` in CSS pixels (`translate3d(-tx, -ty, 0)`).
    pub scroll: Option<[f32; 2]>,
    /// Extra WAI-ARIA states and relations (`aria-haspopup`, `aria-orientation`,
    /// `aria-autocomplete`, `aria-multiselectable`, `aria-required`, `aria-controls`, `aria-owns`,
    /// `aria-sort`, `aria-keyshortcuts`, `aria-rowspan`, `aria-colspan`).
    pub aria: MirrorAria,
    /// Explicit HTML `dir` (`"rtl"` or `"ltr"`) when this item's resolved `Flow` flips from its
    /// mirror parent's; `None` when inherited.
    pub dir: Option<&'static str>,
    /// Explicit HTML `lang` (`Some(Some(l))` -> tag, `Some(None)` -> `""` reset) when this
    /// item's non-secure language differs from its mirror parent's; `None` when inherited.
    pub lang: Option<Option<crate::text::Language>>,
    /// Custom accessibility action id (`El::a11y_action`) when this button mirrors a custom action.
    pub custom_action: Option<String>,
    /// Test selector identifier (`El::test_id`).
    pub test_id: Option<String>,
    /// Secure password textbox marker (`sec: true` in web automation mode; value stays empty).
    pub secure: bool,
    /// When `true` on a `button` or `link`, `text` goes to `aria-label` rather than visible DOM
    /// text (no visible canvas text, or accessible name differs from visible `runs`).
    pub label_only: bool,
    /// Single-line shaped glyph advance in zoomed CSS pixels for plain `text`/`heading` items.
    pub shaped_width: Option<f32>,
    /// Optional horizontal-inset clip box `[x, y, w, h]` in zoomed CSS pixels relative to `rect`
    /// (set for unfocused single-line textboxes so scrolled text clips at inset edges, not outer box).
    pub clip_box: Option<[f32; 4]>,
}

/// Bit-packed WAI-ARIA boolean flags stored on [`MirrorAria`].
#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct MirrorAriaFlags(u8);

#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
impl MirrorAriaFlags {
    #[doc(hidden)] pub const MULTISELECTABLE: u8 = 1 << 0;
    #[doc(hidden)] pub const REQUIRED: u8 = 1 << 1;
    #[doc(hidden)] pub const MULTILINE: u8 = 1 << 2;
    #[doc(hidden)] pub const READ_ONLY: u8 = 1 << 3;
    #[doc(hidden)] pub const INVALID: u8 = 1 << 4;
    #[doc(hidden)] pub const MODAL: u8 = 1 << 5;
    #[doc(hidden)] pub const PLACEHOLDER_HTML_ONLY: u8 = 1 << 6;

    #[inline]
    #[doc(hidden)] pub const fn has(self, bit: u8) -> bool {
        (self.0 & bit) != 0
    }

    #[inline]
    #[doc(hidden)] pub fn set(&mut self, bit: u8, on: bool) {
        if on {
            self.0 |= bit;
        } else {
            self.0 &= !bit;
        }
    }
}

/// Extra WAI-ARIA states and relations mirrored onto a web DOM item.
#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct MirrorAria {
    pub flags: MirrorAriaFlags,
    pub sorted: Option<bool>,
    pub has_popup: Option<crate::HasPopup>,
    pub orientation: Option<crate::Orientation>,
    pub auto_complete: Option<crate::AutoComplete>,
    pub current: Option<crate::Current>,
    pub role_description: Option<String>,
    pub placeholder: Option<String>,
    pub shortcut: Option<String>,
    pub controls: Option<String>,
    pub owns: Option<String>,
    pub row_count: Option<u32>,
    pub column_count: Option<u32>,
    pub row_index: Option<u32>,
    pub column_index: Option<u32>,
    pub row_span: Option<std::num::NonZeroU32>,
    pub column_span: Option<std::num::NonZeroU32>,
    /// Starting ordinal for an ordered `<ol>` when `start != 1` (HTML `start` attribute).
    pub list_start: Option<u64>,
}

#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
impl MirrorAria {
    #[inline]
    #[doc(hidden)] pub const fn multiselectable(&self) -> bool {
        self.flags.has(MirrorAriaFlags::MULTISELECTABLE)
    }

    #[inline]
    #[doc(hidden)] pub fn set_multiselectable(&mut self, on: bool) {
        self.flags.set(MirrorAriaFlags::MULTISELECTABLE, on);
    }

    #[inline]
    #[doc(hidden)] pub const fn required(&self) -> bool {
        self.flags.has(MirrorAriaFlags::REQUIRED)
    }

    #[inline]
    #[doc(hidden)] pub fn set_required(&mut self, on: bool) {
        self.flags.set(MirrorAriaFlags::REQUIRED, on);
    }

    #[inline]
    #[doc(hidden)] pub const fn multiline(&self) -> bool {
        self.flags.has(MirrorAriaFlags::MULTILINE)
    }

    #[inline]
    #[doc(hidden)] pub fn set_multiline(&mut self, on: bool) {
        self.flags.set(MirrorAriaFlags::MULTILINE, on);
    }

    #[inline]
    #[doc(hidden)] pub const fn read_only(&self) -> bool {
        self.flags.has(MirrorAriaFlags::READ_ONLY)
    }

    #[inline]
    #[doc(hidden)] pub fn set_read_only(&mut self, on: bool) {
        self.flags.set(MirrorAriaFlags::READ_ONLY, on);
    }

    #[inline]
    #[doc(hidden)] pub const fn invalid(&self) -> bool {
        self.flags.has(MirrorAriaFlags::INVALID)
    }

    #[inline]
    #[doc(hidden)] pub fn set_invalid(&mut self, on: bool) {
        self.flags.set(MirrorAriaFlags::INVALID, on);
    }

    #[inline]
    #[doc(hidden)] pub const fn modal(&self) -> bool {
        self.flags.has(MirrorAriaFlags::MODAL)
    }

    #[inline]
    #[doc(hidden)] pub fn set_modal(&mut self, on: bool) {
        self.flags.set(MirrorAriaFlags::MODAL, on);
    }

    /// Whether `placeholder` applies only to the HTML `placeholder` attribute of an automation
    /// input (non-textbox role where `aria-placeholder` is not permitted).
    #[inline]
    #[doc(hidden)] pub const fn placeholder_html_only(&self) -> bool {
        self.flags.has(MirrorAriaFlags::PLACEHOLDER_HTML_ONLY)
    }

    #[inline]
    #[doc(hidden)] pub fn set_placeholder_html_only(&mut self, on: bool) {
        self.flags.set(MirrorAriaFlags::PLACEHOLDER_HTML_ONLY, on);
    }

    #[inline]
    #[doc(hidden)] pub const fn sorted_aria(&self) -> Option<&'static str> {
        match self.sorted {
            Some(true) => Some("ascending"),
            Some(false) => Some("descending"),
            None => None,
        }
    }
}

#[cfg(all(target_pointer_width = "64", any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers"))))]
const _: () = assert!(std::mem::size_of::<MirrorAria>() <= 216);

#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub struct A11yFont {
    /// `"sans"`, `"mono"` or a family name.
    pub family: String,
    pub weight: f32,
    pub line_height: f32,
    pub tracking: f32,
    pub italic: bool,
    /// Logical alignment: `"start"`, `"center"` or `"end"`.
    pub align: &'static str,
    /// CSS `text-transform`: `"uppercase"` or `"lowercase"` when `El::text_case` is set.
    pub text_transform: Option<&'static str>,
}

#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub struct A11yRun {
    pub text: String,
    pub href: Option<String>,
    pub path: Option<String>,
    pub link: Option<usize>,
    pub description: Option<String>,
    /// Optional `[x, y, w, h]` box in CSS pixels relative to the parent item's content origin
    /// (set for `rune::positioned_text` lines and inline links).
    pub rect: Option<[f32; 4]>,
    /// Explicit per-span BCP 47 language override (`SpanStyle::lang`), when differing from the
    /// enclosing item's language.
    pub lang: Option<crate::text::Language>,
    /// Whether this run is inside a semantic `mark` highlight (`TextHighlight::mark(true)`).
    pub mark: bool,
    /// Shaped glyph advance in zoomed CSS pixels for an inline calibrated line run.
    pub shaped_width: Option<f32>,
    /// Remaining width in zoomed CSS pixels to the wrap boundary after a soft-wrapped inline line.
    pub soft_wrap_slack: Option<f32>,
    /// Emit a literal space separator before this run (first run of a subsequent sibling leaf
    /// or after an explicit line break / skipped blank line inside a control, never between
    /// soft-wrapped lines of the same text leaf).
    pub sep_before: bool,
}

#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
impl A11yRun {
    #[doc(hidden)] pub fn plain(text: String) -> Self {
        A11yRun { text, href: None, path: None, link: None, description: None, rect: None, lang: None, mark: false, shaped_width: None, soft_wrap_slack: None, sep_before: false }
    }

    #[doc(hidden)] pub fn is_plain(&self) -> bool {
        self.href.is_none() && self.link.is_none() && self.rect.is_none() && self.lang.is_none() && !self.mark
            && self.shaped_width.is_none() && self.soft_wrap_slack.is_none() && !self.sep_before
    }
}

#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
impl A11yItem {
    #[doc(hidden)] pub fn new(kind: &'static str, path: &str, rect: [f32; 4]) -> Self {
        A11yItem { kind, path: path.to_owned(), rect, font_size: 0.0, level: None, expanded: None, text: String::new(),
            runs: Vec::new(), tag: None, role: None, parent: None, id: None, href: None, font: None, selectable: false, description: String::new(), value: String::new(), pressed: None, selected: None, checked: None, set: None,
            live: None, range: None, value_text: String::new(), disabled: false, disabled_pressable: false, busy: false, scroll: None, aria: MirrorAria::default(), dir: None, lang: None, custom_action: None, test_id: None, secure: false,
            label_only: false, shaped_width: None, clip_box: None }
    }

    #[doc(hidden)] pub fn to_json(&self) -> Value {
        Value::Object(patch::item_json_fields(self, self.parent))
    }
}

#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub fn family_name(family: crate::tok::Family) -> String {
    match family {
        crate::tok::Family::Sans => "sans".into(),
        crate::tok::Family::Mono | crate::tok::Family::SystemMono => "mono".into(),
        crate::tok::Family::Named(name) => {
            let clean = sanitize_font_family(name);
            if clean.is_empty() { "sans".into() } else { clean }
        }
    }
}

#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub fn align_name(align: crate::el::Align) -> &'static str {
    match align {
        crate::el::Align::Center => "center",
        crate::el::Align::End => "end",
        crate::el::Align::Start => "start",
    }
}

#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
fn flow_name(flow: crate::el::Flow) -> &'static str {
    match flow {
        crate::el::Flow::Ltr => "ltr",
        crate::el::Flow::Rtl => "rtl",
    }
}

#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[derive(Clone, Copy, PartialEq, Eq)]
enum CheckedAttr { Pressed, Checked, Selected }

/// Which ARIA state attribute carries `El::checked` for `aria_role` (`None` is an HTML `<button>`).
#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
fn checked_attr(aria_role: Option<&str>) -> Option<CheckedAttr> {
    match aria_role {
        None | Some("button") => Some(CheckedAttr::Pressed),
        Some("checkbox" | "radio" | "switch" | "menuitem" | "menuitemcheckbox" | "menuitemradio" | "treeitem") => Some(CheckedAttr::Checked),
        Some("tab" | "option") => Some(CheckedAttr::Selected),
        _ => None,
    }
}

#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
fn checked_str(c: crate::el::Checked) -> &'static str {
    match c { crate::el::Checked::True => "true", crate::el::Checked::False => "false", crate::el::Checked::Mixed => "mixed" }
}

#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
fn live_str(live: crate::LiveRegion) -> &'static str {
    match live {
        crate::LiveRegion::Off => "off",
        crate::LiveRegion::Polite => "polite",
        crate::LiveRegion::Assertive => "assertive",
    }
}

#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
fn effective_live(n: &Node) -> Option<&'static str> {
    n.a11y.live.or_else(|| roles::default_live(n.role())).map(live_str)
}

#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
fn finite_range(n: &Node) -> Option<[f64; 3]> {
    let r = n.a11y.more.as_deref()?.range?;
    (r.min.is_finite() && r.max.is_finite() && r.value.is_finite()).then_some([r.min, r.max, r.value])
}

#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub fn round1(v: f32) -> f32 { (v * 10.0).round() / 10.0 }

#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[allow(dead_code)]
#[doc(hidden)]
pub trait WebA11yCoreExt {
    fn a11y_json(&self) -> String;
}

#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
impl WebA11yCoreExt for RuntimeCore {
    /// Collect semantic DOM items for the current laid-out scene.
    fn a11y_json(&self) -> String {
        let values: Vec<Value> = self.web_a11y_items().iter().map(A11yItem::to_json).collect();
        Value::Array(values).to_string()
    }
}
