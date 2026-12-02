//! Hidden semantic DOM mirror for the browser shell: landmarks, headings, text runs with inline
//! links, links, images and buttons positioned over the canvas so assistive tech, the keyboard
//! and browser Find-in-page see the scene. In a page (`App::web_document`) the rects are in
//! document coordinates and the mirror carries the page's scroll, selection and anchors.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

use serde_json::Value;

use super::*;
use crate::a11y::roles;

mod actions;
mod focus;
pub(crate) mod patch;
pub(crate) mod schedule;
mod sync;
mod text;
mod tree;

pub(crate) use text::clean_slice;

/// Per-frame scroll/commit snapshot used to detect whether scroll or virtual-window movement
/// happened on the current frame rather than comparing against the last flushed mirror.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FrameStamp {
    commits: u64,
    non_virtual_commits: u64,
    scroll_digest: u64,
}

#[derive(Default)]
pub(crate) struct A11yMirror {
    commits: u64,
    non_virtual_commits: u64,
    live_text_gen: u64,
    viewport: (u32, u32),
    zoom: u32,
    scroll_digest: u64,
    positioned_digest: u64,
    /// Scroll/commit stamp observed on the previous frame (`web_a11y_frame_event`).
    last_frame: Option<FrameStamp>,
    /// Whether motion ran at the last build, and when (clock seconds) it was.
    moving: bool,
    built_at: f64,
    built: bool,
    root_dir: Option<&'static str>,
    root_lang: Option<parley::fontique::Language>,
    focused_path: String,
    json: String,
    patch: patch::PatchState,
    patch_json: String,
    /// The focus proxy last sent (`web_a11y_focus`), and the commit, live-text generation, focus and caret selection digest it was read at.
    focus_at: (u64, u64, String, Option<usize>, u64),
    focus_json: String,
}

#[derive(Debug, PartialEq)]
pub(crate) struct A11yItem {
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
    /// Disabled state (`El::disabled` -> `aria-disabled="true"`).
    pub disabled: bool,
    /// Busy state (`El::busy` -> `aria-busy="true"`).
    pub busy: bool,
    /// App-mode scroll viewport offset `[tx, ty]` in CSS pixels (`translate3d(-tx, -ty, 0)`).
    pub scroll: Option<[f32; 2]>,
    /// Extra WAI-ARIA states and relations (`aria-haspopup`, `aria-orientation`,
    /// `aria-autocomplete`, `aria-multiselectable`, `aria-required`, `aria-controls`, `aria-owns`).
    pub aria: MirrorAria,
    /// Explicit HTML `dir` (`"rtl"` or `"ltr"`) when this item's resolved `Flow` flips from its
    /// mirror parent's; `None` when inherited.
    pub dir: Option<&'static str>,
    /// Custom accessibility action id (`El::a11y_action`) when this button mirrors a custom action.
    pub custom_action: Option<String>,
    /// Test selector identifier (`El::test_id`).
    pub test_id: Option<String>,
    /// Secure password textbox marker (`sec: true` in web automation mode; value stays empty).
    pub secure: bool,
}

/// Extra WAI-ARIA states and relations mirrored onto a web DOM item.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct MirrorAria {
    pub multiselectable: bool,
    pub required: bool,
    pub multiline: bool,
    pub read_only: bool,
    pub invalid: bool,
    pub role_description: Option<String>,
    pub placeholder: Option<String>,
    pub has_popup: Option<&'static str>,
    pub orientation: Option<&'static str>,
    pub auto_complete: Option<&'static str>,
    pub current: Option<&'static str>,
    pub controls: Option<String>,
    pub owns: Option<String>,
    pub row_count: Option<usize>,
    pub column_count: Option<usize>,
    pub row_index: Option<usize>,
    pub column_index: Option<usize>,
    /// Starting ordinal for an ordered `<ol>` when `start != 1` (HTML `start` attribute).
    pub list_start: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct A11yFont {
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

pub(crate) fn text_transform_name(case: Option<crate::TextCase>) -> Option<&'static str> {
    match case? {
        crate::TextCase::Uppercase => Some("uppercase"),
        crate::TextCase::Lowercase => Some("lowercase"),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct A11yRun {
    pub text: String,
    pub href: Option<String>,
    pub path: Option<String>,
    pub link: Option<usize>,
    pub description: Option<String>,
    /// Optional `[x, y, w, h]` box in CSS pixels relative to the parent item's content origin
    /// (set for `rune::positioned_text` lines and inline links).
    pub rect: Option<[f32; 4]>,
}

impl A11yRun {
    fn plain(text: String) -> Self {
        A11yRun { text, href: None, path: None, link: None, description: None, rect: None }
    }

    fn is_plain(&self) -> bool {
        self.href.is_none() && self.link.is_none() && self.rect.is_none()
    }
}

impl A11yItem {
    fn new(kind: &'static str, path: &str, rect: [f32; 4]) -> Self {
        A11yItem { kind, path: path.to_owned(), rect, font_size: 0.0, level: None, expanded: None, text: String::new(),
            runs: Vec::new(), tag: None, role: None, parent: None, id: None, href: None, font: None, selectable: false, description: String::new(), value: String::new(), pressed: None, selected: None, checked: None, set: None,
            live: None, range: None, value_text: String::new(), disabled: false, busy: false, scroll: None, aria: MirrorAria::default(), dir: None, custom_action: None, test_id: None, secure: false }
    }

    fn to_json(&self) -> Value {
        Value::Object(patch::item_json_fields(
            self.kind,
            &self.path,
            self.rect,
            self.font_size,
            self.level,
            self.expanded,
            &self.text,
            &self.runs,
            self.tag,
            self.role,
            self.parent,
            self.id.as_deref(),
            self.href.as_deref(),
            self.font.as_ref(),
            self.selectable,
            &self.description,
            &self.value,
            self.pressed,
            self.selected,
            self.checked,
            self.set,
            self.live,
            self.range,
            &self.value_text,
            self.disabled,
            self.busy,
            self.scroll,
            &self.aria,
            self.dir,
            self.custom_action.as_deref(),
            self.test_id.as_deref(),
            self.secure,
        ))
    }
}

/// An element id from a key, for anchors: non-empty ASCII letters, digits, `-` and `_`.
/// Leading digits are valid HTML5 ids (fragment links match verbatim; CSS selectors escape them).
pub(crate) fn anchor_id(key: Option<&str>) -> Option<String> {
    let key = key?;
    let ok = !key.is_empty()
        && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    ok.then(|| key.to_owned())
}

/// Strips control characters and CSS/HTML syntax characters from a font family name so it
/// stays inside a CSS double-quoted string and cannot break out of `<style>` or `cssText`.
pub(crate) fn sanitize_font_family(name: &str) -> String {
    name.chars()
        .filter(|&c| !c.is_control() && !matches!(c, '"' | '\'' | '\\' | ';' | '{' | '}' | '<' | '>'))
        .collect::<String>()
        .trim()
        .to_owned()
}

pub(crate) fn family_name(family: crate::tok::Family) -> String {
    match family {
        crate::tok::Family::Sans => "sans".into(),
        crate::tok::Family::Mono | crate::tok::Family::SystemMono => "mono".into(),
        crate::tok::Family::Named(name) => {
            let clean = sanitize_font_family(name);
            if clean.is_empty() { "sans".into() } else { clean }
        }
    }
}

pub(crate) fn align_name(align: crate::el::Align) -> &'static str {
    match align {
        crate::el::Align::Center => "center",
        crate::el::Align::End => "end",
        crate::el::Align::Start => "start",
    }
}

fn flow_name(flow: crate::el::Flow) -> &'static str {
    match flow {
        crate::el::Flow::Ltr => "ltr",
        crate::el::Flow::Rtl => "rtl",
    }
}

/// Node `n` takes the pointer: a press, drag, gesture or pointer handler, a control, or a field.
/// Hover alone doesn't count; the page's mirror forwards hover to the canvas.
pub(crate) fn takes_pointer(n: &Node) -> bool {
    let h = &n.handlers;
    h.on_press.is_some() || h.on_double_press.is_some() || h.on_secondary_press.is_some() || h.on_middle_press.is_some()
        || h.on_pointer_move.is_some() || h.on_drag.is_some() || h.drag_out.is_some() || h.on_drag_start.is_some()
        || h.gestures.as_ref().is_some_and(|g| g.takes_pointer_gestures())
        || n.input.is_some() || matches!(n.window_drag, crate::el::WindowDrag::Drag | crate::el::WindowDrag::Resize(_))
        || n.a11y.more.as_ref().is_some_and(|m| m.href.is_some())
        || roles::takes_pointer(n.role)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CheckedAttr { Pressed, Checked, Selected }

/// Which ARIA state attribute carries `El::checked` for `aria_role` (`None` is an HTML `<button>`).
fn checked_attr(aria_role: Option<&str>) -> Option<CheckedAttr> {
    match aria_role {
        None | Some("button") => Some(CheckedAttr::Pressed),
        Some("checkbox" | "radio" | "switch" | "menuitem" | "menuitemcheckbox" | "menuitemradio" | "treeitem") => Some(CheckedAttr::Checked),
        Some("tab" | "option") => Some(CheckedAttr::Selected),
        _ => None,
    }
}

fn checked_str(c: crate::el::Checked) -> &'static str {
    match c { crate::el::Checked::True => "true", crate::el::Checked::False => "false", crate::el::Checked::Mixed => "mixed" }
}

fn live_str(live: crate::LiveRegion) -> &'static str {
    match live {
        crate::LiveRegion::Off => "off",
        crate::LiveRegion::Polite => "polite",
        crate::LiveRegion::Assertive => "assertive",
    }
}

fn effective_live(n: &Node) -> Option<&'static str> {
    n.a11y.live.or_else(|| roles::default_live(n.role)).map(live_str)
}

fn finite_range(n: &Node) -> Option<[f64; 3]> {
    let r = n.a11y.more.as_deref()?.range?;
    (r.min.is_finite() && r.max.is_finite() && r.value.is_finite()).then_some([r.min, r.max, r.value])
}

pub(crate) fn round1(v: f32) -> f32 { (v * 10.0).round() / 10.0 }

impl RuntimeCore {
    /// Collect semantic DOM items for the current laid-out scene.
    pub fn a11y_json(&self) -> String {
        let values: Vec<Value> = self.web_a11y_items().iter().map(A11yItem::to_json).collect();
        serde_json::to_string(&values).unwrap_or_else(|_| "[]".into())
    }
}

#[cfg(test)]
#[path = "a11y_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "a11y/mirror_tests.rs"]
mod mirror_tests;
#[cfg(test)]
#[path = "a11y/link_tests.rs"]
mod link_tests;
#[cfg(test)]
#[path = "a11y/role_none_tests.rs"]
mod role_none_tests;
#[cfg(test)]
#[path = "a11y/text_transform_tests.rs"]
mod text_transform_tests;
#[cfg(test)]
#[path = "a11y/test_id_tests.rs"]
mod test_id_tests;
#[cfg(test)]
#[path = "a11y/automation_tests.rs"]
mod automation_tests;
#[cfg(test)]
#[path = "a11y/positioned_tests.rs"]
mod positioned_tests;
