//! Thin compile-time stub for `runtime::selection` (and `runtime::selection_rects_host`, plus the
//! 12 `runtime::virtual_list` selection files mounted by `selection::selectable`) when the
//! `text-selection` feature is disabled outside unit-test builds.
//!
//! Keeps all public `El`/`Tx`/`Runtime` APIs, clipboard/paste queues, Linux primary-selection
//! storage, `App::on_ime` composition state, `CaretFollowCheck`, `PositionedTransform`,
//! `links::origin`, `visibility::rect_in_clip`, `text_marks::pixel_rect`, `link_menu` URL
//! resolution, and `selectable::{range_in, same_keyed_path}` intact while omitting interactive
//! selectable text, caret browsing, link hit-testing/menus, image/selection context menus, touch
//! selection handles, highlight layout reads, `Cx::mark_texts`, `positioned_text` selection
//! painting, and bounded incremental virtual-selection copy.

#![forbid(unsafe_code)]
#![allow(dead_code, unused_variables, clippy::too_many_arguments)]

macro_rules! stub_fns {
    ($($(#[$m:meta])* $v:vis fn $n:ident($($a:tt)*) $(-> $r:ty)? = $b:expr;)*) => {
        $($(#[$m])* #[inline] $v fn $n($($a)*) $(-> $r)? { $b })*
    };
}

macro_rules! stub_voids {
    ($($(#[$m:meta])* $v:vis fn $n:ident($($a:tt)*);)*) => {
        $($(#[$m])* #[inline] $v fn $n($($a)*) {})*
    };
}

#[path = "geom.rs"]
#[doc(hidden)] pub mod geom;
#[path = "runtime.rs"]
#[doc(hidden)] pub mod runtime;

#[doc(hidden)] pub mod blink {
    #[doc(hidden)] pub use rune_core::runtime_pods::caret_blink::{DEFAULT_IDLE_TIMEOUT_SECS as IDLE_TIMEOUT_SECS, idle_timeout_secs};
    use rune_core::machine::{Attempt, Effects};

    use crate::NodeId;
    use crate::platform::caret_blink::CaretBlinkTiming;

    #[derive(Clone, Copy, Debug, PartialEq)]
    #[doc(hidden)] pub enum BlinkMode {
        Hard(CaretBlinkTiming),
        Pulse { period: f64 },
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    #[doc(hidden)] pub struct CaretFingerprint {
        #[doc(hidden)] pub node: NodeId,
        #[doc(hidden)] pub anchor: usize,
        #[doc(hidden)] pub focus: usize,
        #[doc(hidden)] pub upstream: bool,
    }

    impl CaretFingerprint {
        #[inline]
        #[doc(hidden)] pub fn for_input(node: NodeId, edit: &crate::TextEdit) -> Self {
            Self {
                node,
                anchor: edit.anchor,
                focus: edit.focus,
                upstream: matches!(edit.affinity, rune_core::Affinity::Upstream),
            }
        }

        #[inline]
        #[doc(hidden)] pub fn for_browse(
            node: NodeId,
            byte: usize,
            affinity: crate::text::Affinity,
        ) -> Self {
            Self {
                node,
                anchor: byte,
                focus: byte,
                upstream: matches!(affinity, crate::text::Affinity::Upstream),
            }
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    #[doc(hidden)] pub enum BlinkEvent {
        Activity,
        Deactivate,
        Observe {
            target: CaretFingerprint,
            mode: BlinkMode,
            now: f64,
        },
        Tick {
            attempt: Attempt,
            now: f64,
            timing: CaretBlinkTiming,
        },
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    #[doc(hidden)] pub enum BlinkEffect {
        WakeAt(f64),
    }

    #[derive(Clone, Copy, Debug, Default)]
    #[doc(hidden)] pub struct CaretBlink;

    impl CaretBlink {
        stub_fns! {
            #[doc(hidden)] pub fn step(&mut self, _event: BlinkEvent) -> Effects<BlinkEffect> = Effects::none();
            #[doc(hidden)] pub fn alpha(&self) -> f32 = 1.0;
            #[doc(hidden)] pub fn is_pulsing(&self) -> bool = false;
            #[doc(hidden)] pub fn pulsing_state(&self) -> Option<(CaretFingerprint, f64, f64)> = None;
            #[doc(hidden)] pub fn hard_state(&self) -> Option<(CaretFingerprint, f64)> = None;
            #[doc(hidden)] pub fn peek_hard_step(&self, _t: CaretFingerprint, _s: f64, _m: CaretBlinkTiming, _n: f64) -> Option<(f32, Option<f64>)> = None;
            #[doc(hidden)] pub fn peek_pulse_alpha(&self, _t: CaretFingerprint, _s: f64, _p: f64, _n: f64) -> Option<f32> = None;
            #[doc(hidden)] pub fn is_target_node(&self, _node: NodeId) -> bool = false;
            #[doc(hidden)] pub fn due(&self) -> Option<(Attempt, f64)> = None;
            #[doc(hidden)] pub fn paint_stamp(&self) -> u64 = 0;
        }
        stub_voids! {
            #[doc(hidden)] pub fn activity(&mut self);
            #[doc(hidden)] pub fn deactivate(&mut self);
            #[doc(hidden)] pub fn tick_if_due(&mut self, _now: f64, _timing: Option<CaretBlinkTiming>);
        }
    }
}

#[doc(hidden)] pub mod caret {
    use crate::edit::Ime;
    use crate::runtime::input::focus::ReportedLinkFocus;
    use crate::runtime::input::paste::{PasteQueue, PasteRequest};
    use crate::runtime::{HashMap, Node, app_ime};

    #[doc(hidden)] pub mod reflow {
        #[doc(hidden)] pub struct PreReflowCaret;
    }

    #[doc(hidden)] pub struct CaretFollowCheck {
        #[doc(hidden)] pub path: String,
        text_fp: (usize, u64),
        #[doc(hidden)] pub carets: crate::edit::CaretStamp,
    }

    impl CaretFollowCheck {
        #[doc(hidden)] pub fn new(path: String, edit: &crate::TextEdit) -> Self {
            let text_fp = edit
                .certified_text_hash()
                .map_or_else(|| edit.text_fingerprint(), |h| (edit.text.len(), h));
            Self {
                path,
                text_fp,
                carets: edit.caret_stamp(),
            }
        }

        #[doc(hidden)] pub fn changed(&self, path: &str, edit: &crate::TextEdit) -> bool {
            if self.path != path {
                return false;
            }
            if self.carets != edit.caret_stamp() {
                return true;
            }
            let fp = edit
                .certified_text_hash()
                .map_or_else(|| edit.text_fingerprint(), |h| (edit.text.len(), h));
            self.text_fp != fp
        }
    }

    #[doc(hidden)] pub struct TextInputState {
        #[doc(hidden)] pub selectable: super::selectable::phase::TextSel,
        link_reported: Option<Box<ReportedLinkFocus>>,
        #[doc(hidden)] pub input_click: super::click::InputClick,
        #[doc(hidden)] pub text_drag: super::drag::TextDragState,
        #[doc(hidden)] pub handle_drag: super::touch_ui::HandleDrag,
        #[doc(hidden)] pub touch_selection_rev: u64,
        #[doc(hidden)] pub input_scroll: HashMap<String, f32>,
        #[doc(hidden)] pub caret_blink: super::blink::CaretBlink,
        #[doc(hidden)] pub caret: Option<(String, [f32; 4])>,
        #[doc(hidden)] pub caret_watch: bool,
        #[doc(hidden)] pub caret_follow: bool,
        #[doc(hidden)] pub caret_follow_check: Option<CaretFollowCheck>,
        #[doc(hidden)] pub reflow_caret: Option<reflow::PreReflowCaret>,
        app_ime_comp: app_ime::AppComposition,
        #[doc(hidden)] pub app_ime_owner: Option<String>,
        #[doc(hidden)] pub composition_gen: u64,
        #[doc(hidden)] pub ime_option_as_alt: crate::OptionAsAlt,
        #[doc(hidden)] pub ime_purpose: crate::ImePurpose, #[doc(hidden)] pub ime_private: bool, #[doc(hidden)] pub ime_area_override: Option<[f32; 4]>,
        #[doc(hidden)] pub ime_reset: bool,
        #[doc(hidden)] pub ime_empty_preedit: bool,
        #[doc(hidden)] pub dead_key_reset: bool,
        #[doc(hidden)] pub field_tap: bool,
        #[cfg(target_os = "android")]
        #[doc(hidden)] pub last_paste_accepted: bool,
        #[doc(hidden)] pub spell_watch: Option<crate::spell::pause::Watch>,
        #[cfg(target_os = "linux")]
        #[doc(hidden)] pub primary: crate::runtime::primary_selection::PrimarySelection,
        #[doc(hidden)] pub paste_queue: PasteQueue,
        #[doc(hidden)] pub clipboard_read_requests: Vec<crate::ClipboardReadRequest>,
        #[doc(hidden)] pub clipboard_reads: Vec<(u64, bool, crate::el::ReadFn)>,
        #[doc(hidden)] pub primary_reads: Vec<(u64, bool, crate::el::PrimaryReadFn)>,
        #[doc(hidden)] pub clipboard_formats_reads: Vec<(u64, bool, crate::el::FormatsFn)>,
        #[doc(hidden)] pub clipboard_format_reads: Vec<(u64, bool, crate::el::FormatReadFn)>,
        #[doc(hidden)] pub copy_image_callbacks: Vec<(u64, crate::el::CopyImageFn)>,
        #[allow(clippy::type_complexity)]
        #[doc(hidden)] pub pill_copy: Option<(rune_core::zeroize::Zeroizing<String>, Vec<(std::ops::Range<usize>, String)>)>,
        #[doc(hidden)] pub next_clipboard_read: u64,
        #[doc(hidden)] pub clear_secret_request: bool, #[doc(hidden)] pub clear_offer_request: rune_transfer::clipboard::ClearOfferRequest,
        #[doc(hidden)] pub find_copy_request: Option<String>,
        #[doc(hidden)] pub kill_buffer: rune_core::zeroize::Zeroizing<String>,
        #[doc(hidden)] pub key_cause_override: Option<crate::InputCause>,
        #[doc(hidden)] pub pending_period_space: Option<crate::runtime::input::keys::smart_period::PendingPeriodSpace>,
        #[doc(hidden)] pub clipboard: Option<crate::clipboard::MemoryClipboard>,
        preserve_shared_input_pool: bool,
    }

    impl Drop for TextInputState {
        fn drop(&mut self) {
            if !self.preserve_shared_input_pool {
                crate::el::InputSpec::clear_pool();
            }
        }
    }

    impl TextInputState {
        #[inline]
        #[doc(hidden)] pub fn new() -> Self {
            Self {
                selectable: Default::default(),
                link_reported: None,
                input_click: Default::default(),
                text_drag: Default::default(),
                handle_drag: Default::default(),
                touch_selection_rev: 0,
                input_scroll: HashMap::default(),
                caret_blink: Default::default(),
                caret: None,
                caret_watch: false,
                caret_follow: false,
                caret_follow_check: None,
                reflow_caret: None,
                app_ime_comp: Default::default(),
                app_ime_owner: None,
                composition_gen: 0,
                ime_option_as_alt: crate::OptionAsAlt::None,
                ime_purpose: crate::ImePurpose::Normal, ime_private: false, ime_area_override: None,
                ime_reset: false,
                ime_empty_preedit: false,
                dead_key_reset: false,
                field_tap: false,
                #[cfg(target_os = "android")]
                last_paste_accepted: false,
                spell_watch: None,
                #[cfg(target_os = "linux")]
                primary: Default::default(),
                paste_queue: PasteQueue::default(),
                clipboard_read_requests: Vec::new(),
                clipboard_reads: Vec::new(),
                primary_reads: Vec::new(),
                clipboard_formats_reads: Vec::new(),
                clipboard_format_reads: Vec::new(),
                copy_image_callbacks: Vec::new(),
                pill_copy: None,
                next_clipboard_read: 0,
                clear_secret_request: false, clear_offer_request: rune_transfer::clipboard::ClearOfferRequest::None,
                find_copy_request: None,
                kill_buffer: rune_core::zeroize::Zeroizing::new(String::new()),
                key_cause_override: None,
                pending_period_space: None,
                clipboard: None,
                preserve_shared_input_pool: false,
            }
        }

        #[doc(hidden)] pub fn rest(&mut self) {
            crate::el::InputSpec::clear_pool();
            crate::runtime::rest::shrink_map(&mut self.input_scroll, 16);
            self.reflow_caret = None;
            self.pending_period_space = None;
        }

        #[inline]
        fn mark_read_queued<F>(entries: &mut [(u64, bool, F)], id: u64) -> bool {
            let Some((_, queued, _)) = entries.iter_mut().find(|(eid, _, _)| *eid == id) else {
                return false;
            };
            if *queued {
                return false;
            }
            *queued = true;
            true
        }

        #[inline]
        fn take_read<F>(entries: &mut Vec<(u64, bool, F)>, id: u64) -> Option<F> {
            let i = entries.iter().position(|(read, _, _)| *read == id)?;
            Some(entries.remove(i).2)
        }

        #[inline]
        #[doc(hidden)] pub fn has_pill_copy_matching(&self, text: &str, html: &str) -> bool {
            self.pill_copy.as_ref().is_some_and(|(t, pills)| {
                t.as_str() == text && {
                    let frag = crate::TextEdit::from_html(html);
                    frag.pills().count() == pills.len()
                        && frag
                            .pills()
                            .zip(pills)
                            .all(|((r1, id1), (r2, id2))| r1 == *r2 && id1 == id2)
                }
            })
        }

        stub_fns! {
            #[doc(hidden)] pub fn set_preserve_shared_input_pool(&mut self, p: bool) = self.preserve_shared_input_pool = p;
            #[doc(hidden)] pub fn app_ime_composing(&self) -> bool = self.app_ime_comp.composing();
            #[doc(hidden)] pub fn app_preedit(&self) -> Option<&str> = self.app_ime_comp.preedit();
            #[doc(hidden)] pub fn caret_rect(&self) -> Option<[f32; 4]> = self.caret.as_ref().map(|(_, r)| *r);
            #[doc(hidden)] pub fn step_app_ime(&mut self, ev: &Ime) -> crate::machine::Effects<app_ime::AppImeEffect> = self.app_ime_comp.step(ev);
            #[doc(hidden)] pub fn take_app_ime_composing(&mut self) -> Option<String> = self.app_ime_comp.take_composing();
            #[doc(hidden)] pub fn clipboard(&self) -> Option<&crate::clipboard::MemoryClipboard> = self.clipboard.as_ref();
            #[doc(hidden)] pub fn has_clipboard(&self) -> bool = self.clipboard.is_some();
            #[doc(hidden)] pub fn set_clipboard(&mut self, c: crate::clipboard::MemoryClipboard) = self.clipboard = Some(c);
            #[doc(hidden)] pub fn single_line_scroll(&self, path: &str) -> f32 = self.input_scroll.get(path).copied().unwrap_or(0.0);
            #[doc(hidden)] pub fn single_line_caret_box(&self, _t: &crate::text::TextSystem, laid: &crate::text::TextLayout, _i: &crate::el::InputSpec, _r: bool, byte: usize, side: crate::text::Affinity, size: f32) -> crate::text::BoundingBox = laid.view().caret(byte, side, size);
            #[doc(hidden)] pub fn mark_clipboard_read_queued(&mut self, id: u64) -> bool = Self::mark_read_queued(&mut self.clipboard_reads, id);
            #[doc(hidden)] pub fn mark_primary_read_queued(&mut self, id: u64) -> bool = Self::mark_read_queued(&mut self.primary_reads, id);
            #[doc(hidden)] pub fn mark_clipboard_formats_read_queued(&mut self, id: u64) -> bool = Self::mark_read_queued(&mut self.clipboard_formats_reads, id);
            #[doc(hidden)] pub fn mark_clipboard_format_read_queued(&mut self, id: u64) -> bool = Self::mark_read_queued(&mut self.clipboard_format_reads, id);
            #[doc(hidden)] pub fn take_clipboard_read(&mut self, id: u64) -> Option<crate::el::ReadFn> = Self::take_read(&mut self.clipboard_reads, id);
            #[doc(hidden)] pub fn take_primary_read(&mut self, id: u64) -> Option<crate::el::PrimaryReadFn> = Self::take_read(&mut self.primary_reads, id);
            #[doc(hidden)] pub fn take_clipboard_formats_read(&mut self, id: u64) -> Option<crate::el::FormatsFn> = Self::take_read(&mut self.clipboard_formats_reads, id);
            #[doc(hidden)] pub fn take_clipboard_format_read(&mut self, id: u64) -> Option<crate::el::FormatReadFn> = Self::take_read(&mut self.clipboard_format_reads, id);
            #[doc(hidden)] pub fn take_copy_image_callback(&mut self, id: u64) -> Option<crate::el::CopyImageFn> = self.copy_image_callbacks.iter().position(|(k, _)| *k == id).map(|i| self.copy_image_callbacks.remove(i).1);
            #[doc(hidden)] pub fn set_shift(&mut self, shift: bool) = self.selectable.shift = shift;
            #[doc(hidden)] pub fn shift(&self) -> bool = self.selectable.shift;
            #[doc(hidden)] pub fn bump_touch_selection_rev(&mut self) = self.touch_selection_rev = self.touch_selection_rev.wrapping_add(1);
            #[doc(hidden)] pub fn link_focus(&self) -> Option<usize> = None;
            #[doc(hidden)] pub fn link_focus_reported(&self) -> Option<&ReportedLinkFocus> = self.link_reported.as_deref();
            #[doc(hidden)] pub fn link_focus_reported_mut(&mut self) -> &mut Option<Box<ReportedLinkFocus>> = &mut self.link_reported;
            #[doc(hidden)] pub fn link_focused(&self, _n: &Node) -> bool = false;
            #[doc(hidden)] pub fn link_tab(&mut self, _n: &Node, _backward: bool) -> bool = false;
            #[doc(hidden)] pub fn focused_link_id(&self, _n: &Node) -> Option<String> = None;
            #[doc(hidden)] pub fn selection_basis_changed(&self, _commits: u64) -> bool = false;
        }
        stub_voids! {
            #[doc(hidden)] pub fn clear_single_caret_cache(&self);
            #[doc(hidden)] pub fn enter_links(&mut self, _n: &Node, _backward: bool);
            #[doc(hidden)] pub fn blur_links(&mut self);
            #[doc(hidden)] pub fn set_link_focus(&mut self, _k: usize);
            #[doc(hidden)] pub fn clear_input_click(&mut self);
            #[doc(hidden)] pub fn drop_input_drag(&mut self);
            #[doc(hidden)] pub fn on_input_focus_change(&mut self, _focused: Option<&str>);
        }
    }

    #[doc(hidden)] pub struct PendingClipboardRequests {
        #[doc(hidden)] pub clear_secret: bool, #[doc(hidden)] pub clear_offer: rune_transfer::clipboard::ClearOfferRequest,
        #[doc(hidden)] pub find_copy: Option<String>,
        #[doc(hidden)] pub pastes: Vec<PasteRequest>,
        #[doc(hidden)] pub reads: Vec<crate::ClipboardReadRequest>,
    }
}

#[doc(hidden)] pub mod click {
    #[doc(hidden)] pub use super::field_lines::{geometry_word_hit, hit_input_geometry, resolve_input_hit};
    use super::selectable::Unit;
    use crate::runtime::AppDriver;
    use crate::text::{Affinity, TextFlow};

    #[derive(Clone, Copy)]
    #[doc(hidden)] pub struct Hit {
        #[doc(hidden)] pub caret: usize,
        #[doc(hidden)] pub side: Affinity,
    }

    #[derive(Default)]
    #[doc(hidden)] pub struct InputClick;

    impl InputClick {
        stub_fns! {
            #[doc(hidden)] pub fn dragging_path(&self) -> Option<&str> = None;
            #[doc(hidden)] pub fn captured(&self) -> bool = false;
            #[doc(hidden)] pub fn end_press(&mut self) -> bool = false;
        }
        stub_voids! {
            #[doc(hidden)] pub fn clear(&mut self);
            #[doc(hidden)] pub fn clear_last(&mut self);
        }
    }

    stub_fns! {
        #[doc(hidden)] pub fn hit(_e: &crate::edit::TextEdit, _l: TextFlow<'_>, _x: f32, _y: f32, _s: f32, _single: bool) -> Hit = Hit { caret: 0, side: Affinity::Downstream };
        #[doc(hidden)] pub fn unit_at(_e: &crate::edit::TextEdit, h: Hit, _unit: Unit) -> (usize, usize) = (h.caret, h.caret);
    }

    #[derive(Clone, Default)]
    #[doc(hidden)] pub struct ViewEditOverrides {
        #[doc(hidden)] pub byte_order: Option<bool>,
        #[doc(hidden)] pub input_budget: Option<crate::edit::InputBudget>,
    }
    impl ViewEditOverrides {
        stub_fns! { #[doc(hidden)] pub fn from_input(_inp: &crate::el::InputSpec) -> Self = Self::default(); }
    }

    #[doc(hidden)] pub struct SavedEditOverrides;
    impl SavedEditOverrides {
        stub_fns! { #[doc(hidden)] pub fn apply(_e: &mut crate::edit::TextEdit, _o: ViewEditOverrides) -> Self = Self; }
    }

    #[doc(hidden)] pub struct EditOverrideGuard<'a> {
        #[doc(hidden)] pub edit: &'a mut crate::edit::TextEdit,
    }
    impl<'a> EditOverrideGuard<'a> {
        #[inline]
        #[doc(hidden)] pub fn new(
            edit: &'a mut crate::edit::TextEdit,
            _o: ViewEditOverrides,
        ) -> Self {
            Self { edit }
        }
    }
    impl std::ops::Deref for EditOverrideGuard<'_> {
        type Target = crate::edit::TextEdit;
        #[inline]
        fn deref(&self) -> &Self::Target {
            self.edit
        }
    }
    impl std::ops::DerefMut for EditOverrideGuard<'_> {
        #[inline]
        fn deref_mut(&mut self) -> &mut Self::Target {
            self.edit
        }
    }

    #[doc(hidden)] pub struct StateOverrideGuard<'a> {
        #[doc(hidden)] pub app: &'a mut dyn AppDriver,
        #[doc(hidden)] pub access: &'a crate::el::EditFn,
    }
    impl<'a> StateOverrideGuard<'a> {
        #[inline]
        #[doc(hidden)] pub fn new(
            app: &'a mut dyn AppDriver,
            access: &'a crate::el::EditFn,
            _saved: SavedEditOverrides,
        ) -> Self {
            Self { app, access }
        }
    }
}

#[doc(hidden)] pub mod drag {
    #[derive(Clone, Debug, PartialEq, Eq)]
    #[doc(hidden)] pub struct DropCaret {
        #[doc(hidden)] pub path: String,
        #[doc(hidden)] pub byte: usize,
        #[doc(hidden)] pub side: crate::text::Affinity,
    }

    #[doc(hidden)] pub struct TextDragDrop {
        #[doc(hidden)] pub source_path: String,
        #[doc(hidden)] pub target_path: String,
        #[doc(hidden)] pub source_range: (usize, usize),
        #[doc(hidden)] pub drop_offset: usize,
        #[doc(hidden)] pub copy: bool,
        #[doc(hidden)] pub source_read_only: bool,
        #[doc(hidden)] pub plain_text: Option<String>,
    }

    #[derive(Default)]
    #[doc(hidden)] pub struct TextDragState;

    impl TextDragState {
        stub_fns! {
            #[doc(hidden)] pub fn is_active(&self) -> bool = false;
            #[doc(hidden)] pub fn is_engaged(&self) -> bool = false;
            #[doc(hidden)] pub fn is_active_selectable(&self) -> bool = false;
            #[doc(hidden)] pub fn drop_caret(&self) -> Option<&DropCaret> = None;
            #[doc(hidden)] pub fn drop_caret_for(&self, _p: &str) -> Option<(usize, crate::text::Affinity)> = None;
            #[doc(hidden)] pub fn cancel(&mut self) -> bool = false;
        }
        stub_voids! { #[doc(hidden)] pub fn set_external_caret(&mut self, _c: Option<DropCaret>); }
    }
}

#[doc(hidden)] pub mod field_lines_lazy {
    use std::rc::{Rc, Weak};
    use super::field_lines::{FieldLine, FieldLinesStamp};
    #[derive(Clone, Default)] #[doc(hidden)] pub struct WeakParagraphLayout(pub(crate) Weak<crate::text::ParagraphLayout>);
    impl WeakParagraphLayout { #[doc(hidden)] pub fn into_inner(self) -> Weak<crate::text::ParagraphLayout> { self.0 } }
    impl std::fmt::Debug for WeakParagraphLayout { fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("Weak") } }
    impl PartialEq for WeakParagraphLayout { fn eq(&self, _: &Self) -> bool { true } }
    #[derive(Clone)] #[doc(hidden)] pub struct FocusedFieldLinesSource {
        #[doc(hidden)] pub stamp: FieldLinesStamp, #[doc(hidden)] pub layout: Weak<crate::text::ParagraphLayout>,
        #[doc(hidden)] pub content: Rc<str>, #[doc(hidden)] pub origin: [f32; 2],
        #[doc(hidden)] pub scale: f32, #[doc(hidden)] pub drawn_scale: f32,
        #[doc(hidden)] pub zoom: f32, #[doc(hidden)] pub line_px: f32,
    }
    impl std::fmt::Debug for FocusedFieldLinesSource { fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("FocusedFieldLinesSource") } }
    impl PartialEq for FocusedFieldLinesSource { fn eq(&self, _: &Self) -> bool { true } }
    #[derive(Clone, Debug, PartialEq)] #[doc(hidden)] pub enum FocusedFieldLinesOrLazy {
        None, Reused { stamp: FieldLinesStamp, layout: Option<WeakParagraphLayout> }, Fresh { lines: Vec<FieldLine>, reuse: Option<(FieldLinesStamp, Box<[u8]>)> }, Lazy(FocusedFieldLinesSource),
    }
}
#[doc(hidden)] pub mod field_lines {
    pub use rune_el::runtime::field_lines::{TextCaretGeometry, TextLine};

    #[derive(Clone, Debug, PartialEq)]
    #[doc(hidden)] pub struct FieldLine {
        #[doc(hidden)] pub range: std::ops::Range<usize>,
        #[doc(hidden)] pub rect: [f32; 4],
        #[doc(hidden)] pub lengths: Vec<u8>,
        #[doc(hidden)] pub positions: Vec<f32>,
        #[doc(hidden)] pub widths: Vec<f32>,
        #[doc(hidden)] pub rtl: bool,
        #[doc(hidden)] pub continues_line: bool,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    #[doc(hidden)] pub struct FieldLinesStamp(());
    impl FieldLinesStamp { #[doc(hidden)] #[inline] pub fn matches_layout(self, _: &crate::text::ParagraphLayout) -> bool { false } }

    #[derive(Clone, Debug, PartialEq)]
    #[doc(hidden)] pub enum FocusedFieldLines {
        None,
        Reused(FieldLinesStamp),
        Fresh { lines: Vec<FieldLine>, reuse: Option<(FieldLinesStamp, Box<[u8]>)> },
    }
    #[doc(hidden)] pub fn field_line_from_run(_run: crate::runtime::semantic::Line, _zoom: f32) -> FieldLine {
        FieldLine { range: 0..0, rect: [0.0; 4], lengths: Vec::new(), positions: Vec::new(), widths: Vec::new(), rtl: false, continues_line: false }
    }

    stub_fns! {
        #[doc(hidden)] pub fn hit_input_geometry(_e: &crate::edit::TextEdit, _l: &[crate::el::TextGeometryLine], _x: f32, _y: f32) -> Option<super::click::Hit> = None;
        #[doc(hidden)] pub fn geometry_glyph_offset(_e: &crate::edit::TextEdit, _l: &[crate::el::TextGeometryLine], _x: f32, _y: f32) -> Option<usize> = None;
        #[doc(hidden)] pub fn geometry_word_hit(_e: &crate::edit::TextEdit, _l: &[crate::el::TextGeometryLine], _h: super::click::Hit, _x: f32, _y: f32) -> Option<(usize, usize)> = None;
        #[doc(hidden)] pub fn resolve_input_hit(_e: &crate::edit::TextEdit, _g: Option<(&[crate::el::TextGeometryLine], [f32; 2])>, _lp: Option<(&crate::text::TextLayout, [f32; 2])>, _s: f32, _single: bool) -> Option<super::click::Hit> = None;
    }
}

#[doc(hidden)] pub mod highlight_reads {
    pub use rune_el::runtime::highlight_reads::*;
}

#[doc(hidden)] pub mod host {
    pub use rune_el::runtime::virtual_selection_host::*;
}

#[doc(hidden)] pub mod image_menu {
    pub use rune_el::runtime::image_menu::ImageMenu;
}

#[doc(hidden)] pub mod link_menu {
    use crate::el::{LinkIds, TextFlags, TextSpec};

    #[inline]
    #[doc(hidden)] pub fn link_url(spec: &TextSpec, l: &crate::Link) -> Option<String> {
        (l.role == "link")
            .then(|| spec.resolved_link_href(l, LinkIds::Absolute))
            .flatten()
    }

    #[inline]
    #[doc(hidden)] pub fn link_address(spec: &TextSpec, l: &crate::Link) -> Option<String> {
        (!spec.flags.has(TextFlags::NO_LINK_MENU))
            .then(|| link_url(spec, l))
            .flatten()
    }
}

#[doc(hidden)] pub mod links {
    use crate::color::Color;
    use crate::el::TextSpec;
    use crate::runtime::{Node, text_height, text_width, text_x_flow, text_y};
    use crate::text::{PaintedDeco, Piece, TextFlow};

    #[inline] #[doc(hidden)] pub fn link_count(_n: &Node) -> usize { 0 }

    #[derive(Clone, Copy, Default)]
    #[doc(hidden)] pub struct LinkFx;

    impl LinkFx {
        stub_fns! {
            #[doc(hidden)] pub fn is_empty(&self) -> bool = true;
            #[doc(hidden)] pub fn glyph_color(&self, _byte: u32) -> Option<Color> = None;
            #[doc(hidden)] pub fn has_underline(&self, _byte: u32) -> bool = false;
            #[doc(hidden)] pub fn has_decoration_override(&self) -> bool = false;
        }
        stub_voids! {
            #[doc(hidden)] pub fn collect_decoration_overrides(&self, _out: &mut Vec<(u32, u32, Option<crate::text::TextDecoration>)>);
            #[doc(hidden)] pub fn decos_piece(&self, _p: &Piece<'_>, _len: usize, _s: f32, _o: [f32; 2], _out: &mut Vec<PaintedDeco>);
        }
    }

    #[doc(hidden)] pub fn origin(
        inset: [f32; 4],
        spec: &TextSpec,
        flow: TextFlow<'_>,
        rect: [f32; 4],
        s: f32,
        k: f32,
    ) -> [f32; 2] {
        let x = text_x_flow(
            spec,
            rect[0] + inset[0] * k,
            rect[2] - inset[2] * k,
            text_width(flow.full_width() * k) / s,
            flow,
            k / s,
        );
        let y = text_y(
            spec,
            rect[1] + inset[1] * k,
            rect[3] - inset[3] * k,
            text_height(spec, flow, s) * k / s,
        );
        [x, y]
    }
}

#[doc(hidden)] pub mod lookup {
    #[derive(Clone, Debug, PartialEq)]
    #[doc(hidden)] pub struct LookupWord {
        #[doc(hidden)] pub word: String,
        #[doc(hidden)] pub baseline_origin: [f32; 2],
        #[doc(hidden)] pub font_size: f32,
    }
}

#[doc(hidden)] pub mod positioned {
    use crate::text::PositionedText;

    #[derive(Clone, Copy, Debug)]
    #[doc(hidden)] pub struct PositionedTransform {
        #[doc(hidden)] pub ox: f32,
        #[doc(hidden)] pub oy: f32,
        #[doc(hidden)] pub sx: f32,
        #[doc(hidden)] pub sy: f32,
    }

    impl PositionedTransform {
        #[doc(hidden)] pub fn from_window_box(
            inset: [f32; 4],
            pt: &PositionedText,
            rect: [f32; 4],
            z: f32,
        ) -> Self {
            Self::from_scaled(inset, pt, rect, z)
        }

        #[doc(hidden)] pub fn from_device_box(
            inset: [f32; 4],
            pt: &PositionedText,
            zr: [f32; 4],
            zk: f32,
            s: f32,
        ) -> Self {
            Self::from_scaled(inset, pt, zr, zk * s)
        }

        fn from_scaled(inset: [f32; 4], pt: &PositionedText, r: [f32; 4], k: f32) -> Self {
            let cw = (r[2] - r[0] - (inset[0] + inset[2]) * k).max(0.0);
            let ch = (r[3] - r[1] - (inset[1] + inset[3]) * k).max(0.0);
            let [sx, sy] = match pt.view_box_size() {
                Some(_) => pt.scale_for(cw, ch),
                None => [k, k],
            };
            Self {
                ox: r[0] + inset[0] * k,
                oy: r[1] + inset[1] * k,
                sx,
                sy,
            }
        }

        stub_fns! {
            #[doc(hidden)] pub fn to_source(self, x: f32, y: f32) -> Option<[f32; 2]> = (self.sx > 1e-6 && self.sy > 1e-6 && x.is_finite() && y.is_finite()).then(|| [(x - self.ox) / self.sx, (y - self.oy) / self.sy]);
            #[doc(hidden)] pub fn rect_xywh(self, r: [f32; 4]) -> [f32; 4] = [self.ox + r[0] * self.sx, self.oy + r[1] * self.sy, r[2] * self.sx, r[3] * self.sy];
            #[doc(hidden)] pub fn rect_x0y0x1y1(self, r: [f32; 4]) -> [f32; 4] = [self.ox + r[0] * self.sx, self.oy + r[1] * self.sy, self.ox + (r[0] + r[2]) * self.sx, self.oy + (r[1] + r[3]) * self.sy];
        }

        #[inline]
        #[doc(hidden)] pub fn pixel_rect(self, r: [f32; 4]) -> [f32; 4] {
            let [x0, y0, x1, y1] = self.rect_x0y0x1y1(r).map(f32::round);
            [x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0)]
        }
    }
}

#[doc(hidden)] pub mod rects_stub {
    use std::rc::Rc;

    #[doc(hidden)] pub use rune_el::runtime::selection_rects::*;

    #[derive(Debug)]
    #[doc(hidden)] pub struct FieldSelectionCache {
        #[doc(hidden)] pub displayed_ranges: Box<[(usize, usize)]>,
        #[doc(hidden)] pub boxes: Rc<[[f32; 4]]>,
    }

    #[derive(Debug)]
    #[doc(hidden)] pub struct FieldSelectionBoundsCache;

    impl crate::runtime::layout_read::LayoutSeen {
        #[inline]
        #[doc(hidden)] pub fn clear_field_selection_cache(&self) {
            *self.field_selection_cache.borrow_mut() = None;
        }
        #[inline]
        #[doc(hidden)] pub fn clear_field_selection_bounds_cache(&self) {
            *self.field_selection_bounds_cache.borrow_mut() = None;
        }
        #[inline]
        #[doc(hidden)] pub fn note_field_selection_seen_updated(&mut self) {}
        #[inline]
        #[doc(hidden)] pub fn drop_unshared_field_selection_cache(&mut self) {
            *self.field_selection_cache.get_mut() = None;
        }
        #[inline]
        #[doc(hidden)] pub fn drop_field_selection_bounds_cache(&mut self) {
            *self.field_selection_bounds_cache.get_mut() = None;
        }
        #[inline]
        #[doc(hidden)] pub fn field_selection_bounds_cache_bytes(&self) -> usize {
            0
        }
        #[inline]
        #[doc(hidden)] pub fn field_selection_changed_for_keys<'a>(
            &self,
            _now: &FieldSelection,
            _keys: impl Iterator<Item = &'a str>,
        ) -> bool {
            false
        }
        #[inline]
        #[doc(hidden)] pub fn field_selection_bounds_changed_for_keys<'a>(
            &self,
            _now: &FieldSelectionBounds,
            _keys: impl Iterator<Item = &'a str>,
        ) -> bool {
            false
        }
    }
}

#[doc(hidden)] pub use runtime::selectable;

#[doc(hidden)] pub mod text_marks {
    use crate::render::Instance;
    use crate::text::{BoundingBox, TextFlow};

    pub use rune_el::runtime::text_marks::TextMark;

    stub_voids! {
        #[doc(hidden)] pub fn push_mark(_o: &mut Vec<Instance>, _sr: &mut Vec<usize>, _f: TextFlow<'_>, _c: &str, _r: (usize, usize), _laid: impl Fn(usize, usize) -> (usize, usize), _or: [f32; 2], _k: f32, _fi: [f32; 4], _cl: [f32; 4], _fa: [f32; 4]);
    }

    #[inline]
    #[doc(hidden)] pub fn pixel_rect(origin: [f32; 2], bb: BoundingBox, k: f32) -> [f32; 4] {
        let [x0, y0, x1, y1] = [
            origin[0] + bb.x0 * k,
            origin[1] + bb.y0 * k,
            origin[0] + bb.x1 * k,
            origin[1] + bb.y1 * k,
        ]
        .map(f32::round);
        [x0, y0, x1 - x0, y1 - y0]
    }
}

#[doc(hidden)] pub mod touch_ui {
    #[doc(hidden)] pub use rune_el::runtime::touch_ui::{Handle, HandleAnchor, TouchHandleOp};
    pub use rune_el::runtime::touch_ui::{
        TouchHandleAnchor, TouchSelectionHandle, TouchSelectionKind, TouchSelectionSnapshot,
    };

    #[derive(Clone, Debug, Default, PartialEq)]
    #[doc(hidden)] pub enum HandleDrag {
        #[default]
        Idle,
        Field(Box<(Box<str>, Handle, usize, (f32, f32))>),
        Selectable {
            handle: Handle,
            pos: (f32, f32),
        },
        Host(Box<(Box<str>, (f32, f32))>),
    }
}

#[doc(hidden)] pub mod visibility {
    #[inline]
    #[doc(hidden)] pub fn rect_in_clip(rect: [f32; 4], clip: [f32; 4]) -> bool {
        rect[2] > 0.0
            && rect[3] > 0.0
            && rect[0] + rect[2] > clip[0]
            && rect[0] < clip[2]
            && rect[1] + rect[3] > clip[1]
            && rect[1] < clip[3]
    }
}
