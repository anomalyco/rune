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
mod geom;
#[path = "runtime.rs"]
mod runtime;

pub(crate) mod blink {
    use rune_core::machine::{Attempt, Effects};

    use crate::NodeId;
    use crate::platform::caret_blink::CaretBlinkTiming;

    #[derive(Clone, Copy, Debug, PartialEq)]
    pub(crate) enum BlinkMode {
        Hard(CaretBlinkTiming),
        Pulse { period: f64 },
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub(crate) struct CaretFingerprint {
        pub(crate) node: NodeId,
        pub(crate) anchor: usize,
        pub(crate) focus: usize,
        pub(crate) upstream: bool,
    }

    impl CaretFingerprint {
        #[inline]
        pub(crate) fn for_input(node: NodeId, edit: &crate::TextEdit) -> Self {
            Self {
                node,
                anchor: edit.anchor,
                focus: edit.focus,
                upstream: matches!(edit.affinity, rune_core::Affinity::Upstream),
            }
        }

        #[inline]
        pub(crate) fn for_browse(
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
    pub(crate) enum BlinkEvent {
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
    pub(crate) enum BlinkEffect {
        WakeAt(f64),
    }

    #[derive(Clone, Copy, Debug, Default)]
    pub(crate) struct CaretBlink;

    impl CaretBlink {
        stub_fns! {
            pub(crate) fn step(&mut self, _event: BlinkEvent) -> Effects<BlinkEffect> = Effects::none();
            pub(crate) fn alpha(&self) -> f32 = 1.0;
            pub(crate) fn is_pulsing(&self) -> bool = false;
            pub(in crate::runtime) fn pulsing_state(&self) -> Option<(CaretFingerprint, f64, f64)> = None;
            pub(in crate::runtime) fn hard_state(&self) -> Option<(CaretFingerprint, f64)> = None;
            pub(in crate::runtime) fn peek_hard_step(&self, _t: CaretFingerprint, _s: f64, _m: CaretBlinkTiming, _n: f64) -> Option<(f32, Option<f64>)> = None;
            pub(in crate::runtime) fn peek_pulse_alpha(&self, _t: CaretFingerprint, _s: f64, _p: f64, _n: f64) -> Option<f32> = None;
            pub(crate) fn is_target_node(&self, _node: NodeId) -> bool = false;
            pub(crate) fn due(&self) -> Option<(Attempt, f64)> = None;
            pub(in crate::runtime) fn paint_stamp(&self) -> u64 = 0;
        }
        stub_voids! {
            pub(crate) fn activity(&mut self);
            pub(crate) fn deactivate(&mut self);
            pub(crate) fn tick_if_due(&mut self, _now: f64, _timing: Option<CaretBlinkTiming>);
        }
    }
}

pub(in crate::runtime) mod caret {
    use crate::edit::Ime;
    use crate::runtime::input::focus::ReportedLinkFocus;
    use crate::runtime::input::paste::{PasteQueue, PasteRequest};
    use crate::runtime::{HashMap, Node, app_ime};

    pub(in crate::runtime) mod reflow {
        pub(in crate::runtime) struct PreReflowCaret;
    }

    pub(in crate::runtime) struct CaretFollowCheck {
        path: String,
        text_fp: (usize, u64),
        carets: crate::edit::CaretStamp,
    }

    impl CaretFollowCheck {
        pub(in crate::runtime) fn new(path: String, edit: &crate::TextEdit) -> Self {
            let text_fp = edit
                .certified_text_hash()
                .map_or_else(|| edit.text_fingerprint(), |h| (edit.text.len(), h));
            Self {
                path,
                text_fp,
                carets: edit.caret_stamp(),
            }
        }

        pub(in crate::runtime) fn changed(&self, path: &str, edit: &crate::TextEdit) -> bool {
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

    pub(crate) struct TextInputState {
        pub(in crate::runtime) selectable: super::selectable::phase::TextSel,
        link_reported: Option<Box<ReportedLinkFocus>>,
        pub(in crate::runtime) input_click: super::click::InputClick,
        pub(in crate::runtime) text_drag: super::drag::TextDragState,
        pub(in crate::runtime) handle_drag: super::touch_ui::HandleDrag,
        pub(in crate::runtime) touch_selection_rev: u64,
        pub(crate) input_scroll: HashMap<String, f32>,
        pub(in crate::runtime) caret_blink: super::blink::CaretBlink,
        pub(in crate::runtime) caret: Option<(String, [f32; 4])>,
        pub(in crate::runtime) caret_watch: bool,
        pub(in crate::runtime) caret_follow: bool,
        pub(in crate::runtime) caret_follow_check: Option<CaretFollowCheck>,
        pub(in crate::runtime) reflow_caret: Option<reflow::PreReflowCaret>,
        app_ime_comp: app_ime::AppComposition,
        pub(in crate::runtime) app_ime_owner: Option<String>,
        pub(in crate::runtime) composition_gen: u64,
        pub(crate) ime_option_as_alt: crate::OptionAsAlt,
        pub(crate) ime_purpose: crate::ImePurpose,
        pub(crate) ime_reset: bool,
        pub(crate) ime_empty_preedit: bool,
        pub(crate) dead_key_reset: bool,
        pub(crate) field_tap: bool,
        #[cfg(target_os = "android")]
        pub(crate) last_paste_accepted: bool,
        pub(in crate::runtime) spell_watch: Option<crate::spell::pause::Watch>,
        #[cfg(target_os = "linux")]
        pub(crate) primary: crate::runtime::primary_selection::PrimarySelection,
        pub(crate) paste_queue: PasteQueue,
        pub(crate) clipboard_read_requests: Vec<crate::ClipboardReadRequest>,
        pub(in crate::runtime) clipboard_reads: Vec<(u64, bool, crate::el::ReadFn)>,
        pub(in crate::runtime) primary_reads: Vec<(u64, bool, crate::el::PrimaryReadFn)>,
        pub(in crate::runtime) clipboard_formats_reads: Vec<(u64, bool, crate::el::FormatsFn)>,
        pub(in crate::runtime) clipboard_format_reads: Vec<(u64, bool, crate::el::FormatReadFn)>,
        pub(in crate::runtime) copy_image_callbacks: Vec<(u64, crate::el::CopyImageFn)>,
        #[allow(clippy::type_complexity)]
        pub(in crate::runtime) pill_copy: Option<(
            rune_core::zeroize::Zeroizing<String>,
            Vec<(std::ops::Range<usize>, String)>,
        )>,
        pub(in crate::runtime) next_clipboard_read: u64,
        pub(crate) clear_secret_request: bool,
        pub(in crate::runtime) kill_buffer: rune_core::zeroize::Zeroizing<String>,
        pub(in crate::runtime) key_cause_override: Option<crate::InputCause>,
        clipboard: Option<crate::clipboard::MemoryClipboard>,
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
        pub(in crate::runtime) fn new() -> Self {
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
                ime_purpose: crate::ImePurpose::Normal,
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
                clear_secret_request: false,
                kill_buffer: rune_core::zeroize::Zeroizing::new(String::new()),
                key_cause_override: None,
                clipboard: None,
                preserve_shared_input_pool: false,
            }
        }

        pub(in crate::runtime) fn rest(&mut self) {
            crate::el::InputSpec::clear_pool();
            crate::runtime::rest::shrink_map(&mut self.input_scroll, 16);
            self.reflow_caret = None;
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
        pub(in crate::runtime) fn has_pill_copy_matching(&self, text: &str, html: &str) -> bool {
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
            pub(in crate::runtime) fn set_preserve_shared_input_pool(&mut self, p: bool) = self.preserve_shared_input_pool = p;
            pub(in crate::runtime) fn app_ime_composing(&self) -> bool = self.app_ime_comp.composing();
            pub(crate) fn app_preedit(&self) -> Option<&str> = self.app_ime_comp.preedit();
            pub(crate) fn caret_rect(&self) -> Option<[f32; 4]> = self.caret.as_ref().map(|(_, r)| *r);
            pub(in crate::runtime) fn step_app_ime(&mut self, ev: &Ime) -> crate::machine::Effects<app_ime::AppImeEffect> = self.app_ime_comp.step(ev);
            pub(in crate::runtime) fn take_app_ime_composing(&mut self) -> Option<String> = self.app_ime_comp.take_composing();
            pub(crate) fn clipboard(&self) -> Option<&crate::clipboard::MemoryClipboard> = self.clipboard.as_ref();
            pub(crate) fn has_clipboard(&self) -> bool = self.clipboard.is_some();
            pub(crate) fn set_clipboard(&mut self, c: crate::clipboard::MemoryClipboard) = self.clipboard = Some(c);
            pub(in crate::runtime) fn single_line_scroll(&self, path: &str) -> f32 = self.input_scroll.get(path).copied().unwrap_or(0.0);
            pub(in crate::runtime) fn single_line_caret_box(&self, _t: &crate::text::TextSystem, laid: &crate::text::TextLayout, _i: &crate::el::InputSpec, _r: bool, byte: usize, side: crate::text::Affinity, size: f32) -> crate::text::BoundingBox = laid.view().caret(byte, side, size);
            pub(in crate::runtime) fn mark_clipboard_read_queued(&mut self, id: u64) -> bool = Self::mark_read_queued(&mut self.clipboard_reads, id);
            pub(in crate::runtime) fn mark_primary_read_queued(&mut self, id: u64) -> bool = Self::mark_read_queued(&mut self.primary_reads, id);
            pub(in crate::runtime) fn mark_clipboard_formats_read_queued(&mut self, id: u64) -> bool = Self::mark_read_queued(&mut self.clipboard_formats_reads, id);
            pub(in crate::runtime) fn mark_clipboard_format_read_queued(&mut self, id: u64) -> bool = Self::mark_read_queued(&mut self.clipboard_format_reads, id);
            pub(in crate::runtime) fn take_clipboard_read(&mut self, id: u64) -> Option<crate::el::ReadFn> = Self::take_read(&mut self.clipboard_reads, id);
            pub(in crate::runtime) fn take_primary_read(&mut self, id: u64) -> Option<crate::el::PrimaryReadFn> = Self::take_read(&mut self.primary_reads, id);
            pub(in crate::runtime) fn take_clipboard_formats_read(&mut self, id: u64) -> Option<crate::el::FormatsFn> = Self::take_read(&mut self.clipboard_formats_reads, id);
            pub(in crate::runtime) fn take_clipboard_format_read(&mut self, id: u64) -> Option<crate::el::FormatReadFn> = Self::take_read(&mut self.clipboard_format_reads, id);
            pub(in crate::runtime) fn take_copy_image_callback(&mut self, id: u64) -> Option<crate::el::CopyImageFn> = self.copy_image_callbacks.iter().position(|(k, _)| *k == id).map(|i| self.copy_image_callbacks.remove(i).1);
            pub(in crate::runtime) fn set_shift(&mut self, shift: bool) = self.selectable.shift = shift;
            pub(in crate::runtime) fn shift(&self) -> bool = self.selectable.shift;
            pub(in crate::runtime) fn bump_touch_selection_rev(&mut self) = self.touch_selection_rev = self.touch_selection_rev.wrapping_add(1);
            pub(in crate::runtime) fn link_focus(&self) -> Option<usize> = None;
            pub(in crate::runtime) fn link_focus_reported(&self) -> Option<&ReportedLinkFocus> = self.link_reported.as_deref();
            pub(in crate::runtime) fn link_focus_reported_mut(&mut self) -> &mut Option<Box<ReportedLinkFocus>> = &mut self.link_reported;
            pub(in crate::runtime) fn link_focused(&self, _n: &Node) -> bool = false;
            pub(in crate::runtime) fn link_tab(&mut self, _n: &Node, _backward: bool) -> bool = false;
            pub(in crate::runtime) fn focused_link_id(&self, _n: &Node) -> Option<String> = None;
            pub(in crate::runtime) fn selection_basis_changed(&self, _commits: u64) -> bool = false;
        }
        stub_voids! {
            pub(in crate::runtime) fn clear_single_caret_cache(&self);
            pub(in crate::runtime) fn enter_links(&mut self, _n: &Node, _backward: bool);
            pub(in crate::runtime) fn blur_links(&mut self);
            pub(in crate::runtime) fn set_link_focus(&mut self, _k: usize);
            pub(in crate::runtime) fn clear_input_click(&mut self);
            pub(in crate::runtime) fn drop_input_drag(&mut self);
            pub(in crate::runtime) fn on_input_focus_change(&mut self, _focused: Option<&str>);
        }
    }

    pub(crate) struct PendingClipboardRequests {
        pub(crate) clear_secret: bool,
        pub(crate) pastes: Vec<PasteRequest>,
        pub(crate) reads: Vec<crate::ClipboardReadRequest>,
    }
}

pub(in crate::runtime) mod click {
    pub(in crate::runtime) use super::field_lines::{
        geometry_word_hit, hit_input_geometry, resolve_input_hit,
    };
    use super::selectable::Unit;
    use crate::runtime::AppDriver;
    use crate::text::{Affinity, TextFlow};

    #[derive(Clone, Copy)]
    pub(in crate::runtime) struct Hit {
        pub(in crate::runtime) caret: usize,
        pub(in crate::runtime) side: Affinity,
    }

    #[derive(Default)]
    pub(in crate::runtime) struct InputClick;

    impl InputClick {
        stub_fns! {
            pub(in crate::runtime) fn dragging_path(&self) -> Option<&str> = None;
            pub(in crate::runtime) fn captured(&self) -> bool = false;
            pub(in crate::runtime) fn end_press(&mut self) -> bool = false;
        }
        stub_voids! {
            pub(in crate::runtime) fn clear(&mut self);
            pub(in crate::runtime) fn clear_last(&mut self);
        }
    }

    stub_fns! {
        pub(in crate::runtime) fn hit(_e: &crate::edit::TextEdit, _l: TextFlow<'_>, _x: f32, _y: f32, _s: f32, _single: bool) -> Hit = Hit { caret: 0, side: Affinity::Downstream };
        pub(in crate::runtime) fn unit_at(_e: &crate::edit::TextEdit, h: Hit, _unit: Unit) -> (usize, usize) = (h.caret, h.caret);
    }

    #[derive(Clone, Default)]
    pub(in crate::runtime) struct ViewEditOverrides {
        pub(in crate::runtime) byte_order: Option<bool>,
        pub(in crate::runtime) input_budget: Option<crate::edit::InputBudget>,
    }
    impl ViewEditOverrides {
        stub_fns! { pub(in crate::runtime) fn from_input(_inp: &crate::el::InputSpec) -> Self = Self::default(); }
    }

    pub(in crate::runtime) struct SavedEditOverrides;
    impl SavedEditOverrides {
        stub_fns! { pub(in crate::runtime) fn apply(_e: &mut crate::edit::TextEdit, _o: ViewEditOverrides) -> Self = Self; }
    }

    pub(in crate::runtime) struct EditOverrideGuard<'a> {
        edit: &'a mut crate::edit::TextEdit,
    }
    impl<'a> EditOverrideGuard<'a> {
        #[inline]
        pub(in crate::runtime) fn new(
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

    pub(in crate::runtime) struct StateOverrideGuard<'a> {
        pub(in crate::runtime) app: &'a mut dyn AppDriver,
        pub(in crate::runtime) access: &'a crate::el::EditFn,
    }
    impl<'a> StateOverrideGuard<'a> {
        #[inline]
        pub(in crate::runtime) fn new(
            app: &'a mut dyn AppDriver,
            access: &'a crate::el::EditFn,
            _saved: SavedEditOverrides,
        ) -> Self {
            Self { app, access }
        }
    }
}

pub(in crate::runtime) mod drag {
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(in crate::runtime) struct DropCaret {
        pub(in crate::runtime) path: String,
        pub(in crate::runtime) byte: usize,
        pub(in crate::runtime) side: crate::text::Affinity,
    }

    pub(in crate::runtime) struct TextDragDrop {
        pub(in crate::runtime) source_path: String,
        pub(in crate::runtime) target_path: String,
        pub(in crate::runtime) source_range: (usize, usize),
        pub(in crate::runtime) drop_offset: usize,
        pub(in crate::runtime) copy: bool,
        pub(in crate::runtime) source_read_only: bool,
    }

    #[derive(Default)]
    pub(in crate::runtime) struct TextDragState;

    impl TextDragState {
        stub_fns! {
            pub(in crate::runtime) fn is_active(&self) -> bool = false;
            pub(in crate::runtime) fn is_engaged(&self) -> bool = false;
            pub(in crate::runtime) fn drop_caret(&self) -> Option<&DropCaret> = None;
            pub(in crate::runtime) fn drop_caret_for(&self, _p: &str) -> Option<(usize, crate::text::Affinity)> = None;
            pub(in crate::runtime) fn cancel(&mut self) -> bool = false;
        }
        stub_voids! { pub(in crate::runtime) fn set_external_caret(&mut self, _c: Option<DropCaret>); }
    }
}

pub(crate) mod field_lines {
    pub use rune_el::runtime::field_lines::TextLine;

    #[derive(Clone, Debug, PartialEq)]
    pub(crate) struct FieldLine {
        pub(crate) range: std::ops::Range<usize>,
        pub(crate) rect: [f32; 4],
        pub(crate) lengths: Vec<u8>,
        pub(crate) positions: Vec<f32>,
        pub(crate) widths: Vec<f32>,
        pub(crate) rtl: bool,
        pub(crate) continues_line: bool,
    }

    stub_fns! {
        pub(in crate::runtime) fn hit_input_geometry(_e: &crate::edit::TextEdit, _l: &[crate::el::TextGeometryLine], _x: f32, _y: f32) -> Option<super::click::Hit> = None;
        pub(in crate::runtime) fn geometry_glyph_offset(_e: &crate::edit::TextEdit, _l: &[crate::el::TextGeometryLine], _x: f32, _y: f32) -> Option<usize> = None;
        pub(in crate::runtime) fn geometry_word_hit(_e: &crate::edit::TextEdit, _l: &[crate::el::TextGeometryLine], _h: super::click::Hit, _x: f32, _y: f32) -> Option<(usize, usize)> = None;
        pub(in crate::runtime) fn resolve_input_hit(_e: &crate::edit::TextEdit, _g: Option<(&[crate::el::TextGeometryLine], [f32; 2])>, _lp: Option<(&crate::text::TextLayout, [f32; 2])>, _s: f32, _single: bool) -> Option<super::click::Hit> = None;
    }
}

pub(crate) mod highlight_reads {
    pub use rune_el::runtime::highlight_reads::*;
}

pub(crate) mod host {
    pub use rune_el::runtime::virtual_selection_host::*;
}

pub(crate) mod image_menu {
    pub use rune_el::runtime::image_menu::ImageMenu;
}

pub(crate) mod link_menu {
    use crate::el::{LinkIds, TextFlags, TextSpec};

    #[inline]
    pub(crate) fn link_url(spec: &TextSpec, l: &crate::Link) -> Option<String> {
        (l.role == "link")
            .then(|| spec.resolved_link_href(l, LinkIds::Absolute))
            .flatten()
    }

    #[inline]
    pub(crate) fn link_address(spec: &TextSpec, l: &crate::Link) -> Option<String> {
        (!spec.flags.has(TextFlags::NO_LINK_MENU))
            .then(|| link_url(spec, l))
            .flatten()
    }
}

pub(in crate::runtime) mod links {
    use crate::color::Color;
    use crate::el::TextSpec;
    use crate::runtime::{Node, text_height, text_width, text_x_flow, text_y};
    use crate::text::{PaintedDeco, Piece, TextFlow};

    #[inline]
    pub(in crate::runtime) fn link_count(_n: &Node) -> usize {
        0
    }

    #[derive(Clone, Copy, Default)]
    pub(in crate::runtime) struct LinkFx;

    impl LinkFx {
        stub_fns! {
            pub(in crate::runtime) fn is_empty(&self) -> bool = true;
            pub(in crate::runtime) fn glyph_color(&self, _byte: u32) -> Option<Color> = None;
            pub(in crate::runtime) fn has_underline(&self, _byte: u32) -> bool = false;
        }
        stub_voids! {
            pub(in crate::runtime) fn decos_piece(&self, _p: &Piece<'_>, _len: usize, _s: f32, _o: [f32; 2], _out: &mut Vec<PaintedDeco>);
        }
    }

    pub(crate) fn origin(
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

pub(crate) mod lookup {
    #[derive(Clone, Debug, PartialEq)]
    pub(crate) struct LookupWord {
        pub(crate) word: String,
        pub(crate) baseline_origin: [f32; 2],
        pub(crate) font_size: f32,
    }
}

pub(crate) mod positioned {
    use crate::text::PositionedText;

    #[derive(Clone, Copy, Debug)]
    pub(crate) struct PositionedTransform {
        pub(crate) ox: f32,
        pub(crate) oy: f32,
        pub(crate) sx: f32,
        pub(crate) sy: f32,
    }

    impl PositionedTransform {
        pub(crate) fn from_window_box(
            inset: [f32; 4],
            pt: &PositionedText,
            rect: [f32; 4],
            z: f32,
        ) -> Self {
            Self::from_scaled(inset, pt, rect, z)
        }

        pub(crate) fn from_device_box(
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
            pub(crate) fn to_source(self, x: f32, y: f32) -> Option<[f32; 2]> = (self.sx > 1e-6 && self.sy > 1e-6 && x.is_finite() && y.is_finite()).then(|| [(x - self.ox) / self.sx, (y - self.oy) / self.sy]);
            pub(crate) fn rect_xywh(self, r: [f32; 4]) -> [f32; 4] = [self.ox + r[0] * self.sx, self.oy + r[1] * self.sy, r[2] * self.sx, r[3] * self.sy];
            pub(crate) fn rect_x0y0x1y1(self, r: [f32; 4]) -> [f32; 4] = [self.ox + r[0] * self.sx, self.oy + r[1] * self.sy, self.ox + (r[0] + r[2]) * self.sx, self.oy + (r[1] + r[3]) * self.sy];
        }

        #[inline]
        pub(crate) fn pixel_rect(self, r: [f32; 4]) -> [f32; 4] {
            let [x0, y0, x1, y1] = self.rect_x0y0x1y1(r).map(f32::round);
            [x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0)]
        }
    }
}

pub(crate) mod rects_stub {
    use std::rc::Rc;

    pub(crate) use rune_el::runtime::selection_rects::*;

    #[derive(Debug)]
    pub(crate) struct FieldSelectionCache {
        pub(crate) displayed_ranges: Box<[(usize, usize)]>,
        pub(crate) boxes: Rc<[[f32; 4]]>,
    }

    impl crate::runtime::layout_read::LayoutSeen {
        #[inline]
        pub(in crate::runtime) fn clear_field_selection_cache(&self) {
            *self.field_selection_cache.borrow_mut() = None;
        }
        #[inline]
        pub(in crate::runtime) fn note_field_selection_seen_updated(&mut self) {}
        #[inline]
        pub(in crate::runtime) fn drop_unshared_field_selection_cache(&mut self) {
            *self.field_selection_cache.get_mut() = None;
        }
        #[inline]
        pub(in crate::runtime) fn field_selection_changed_for_keys<'a>(
            &self,
            _now: &FieldSelection,
            _keys: impl Iterator<Item = &'a str>,
        ) -> bool {
            false
        }
    }
}

pub(crate) use runtime::selectable;

pub(crate) mod text_marks {
    use crate::render::Instance;
    use crate::text::{BoundingBox, TextFlow};

    pub use rune_el::runtime::text_marks::TextMark;

    stub_voids! {
        pub(in crate::runtime) fn push_mark(_o: &mut Vec<Instance>, _sr: &mut Vec<usize>, _f: TextFlow<'_>, _c: &str, _r: (usize, usize), _laid: impl Fn(usize, usize) -> (usize, usize), _or: [f32; 2], _k: f32, _fi: [f32; 4], _cl: [f32; 4], _fa: [f32; 4]);
    }

    #[inline]
    pub(in crate::runtime) fn pixel_rect(origin: [f32; 2], bb: BoundingBox, k: f32) -> [f32; 4] {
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

pub(crate) mod touch_ui {
    pub(crate) use rune_el::runtime::touch_ui::{Handle, HandleAnchor, TouchHandleOp};
    pub use rune_el::runtime::touch_ui::{
        TouchHandleAnchor, TouchSelectionHandle, TouchSelectionKind, TouchSelectionSnapshot,
    };

    #[derive(Clone, Debug, Default, PartialEq)]
    pub(in crate::runtime) enum HandleDrag {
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

pub(in crate::runtime) mod visibility {
    #[inline]
    pub(in crate::runtime) fn rect_in_clip(rect: [f32; 4], clip: [f32; 4]) -> bool {
        rect[2] > 0.0
            && rect[3] > 0.0
            && rect[0] + rect[2] > clip[0]
            && rect[0] < clip[2]
            && rect[1] + rect[3] > clip[1]
            && rect[1] < clip[3]
    }
}
