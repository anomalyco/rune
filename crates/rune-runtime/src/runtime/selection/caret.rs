//! The focused text field's caret in window points, for views (`Cx::caret`) and tools
//! (`ElementInfo::caret`). It comes from layout, not the drawn frame, so a view that reads it
//! is re-measured in the same commit when an edit moves it.
use super::*;

#[doc(hidden)] pub mod reflow;

/// Snapshot of a focused field's text fingerprint and caret before an `El::on_input_key` handler runs.
#[doc(hidden)] pub struct CaretFollowCheck {
    #[doc(hidden)] pub path: String,
    text_fp: (usize, u64),
    carets: crate::edit::CaretStamp,
}

impl CaretFollowCheck {
    #[doc(hidden)] pub fn new(path: String, edit: &crate::TextEdit) -> Self {
        // Detached frame snapshots carry a certified hash; live app-owned `TextEdit` models have
        // `certified == false` and always hash live bytes so out-of-band `pub edit.text` writes
        // are never missed.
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
        if self.path != path { return false; }
        if self.carets != edit.caret_stamp() { return true; }
        let fp = edit
            .certified_text_hash()
            .map_or_else(|| edit.text_fingerprint(), |h| (edit.text.len(), h));
        self.text_fp != fp
    }
}

#[derive(Clone, Copy)]
struct SingleCaretEntry {
    layout_id: std::num::NonZeroU64,
    #[doc(hidden)] pub byte: usize,
    #[doc(hidden)] pub side: crate::text::Affinity,
    size_bits: u32,
    #[doc(hidden)] pub bb: [f32; 4],
}

/// Text selection, links, field click/scroll, caret, IME, spellcheck and clipboard state owned by
/// [`RuntimeCore`].
#[doc(hidden)] pub struct TextInputState {
    /// The selection in `El::selectable` text.
    #[doc(hidden)] pub selectable: selectable::phase::TextSel,
    /// `Tx::text_selection`'s snapshot, kept while neither a commit nor the selection changed.
    #[doc(hidden)] pub sel_snapshot: std::cell::RefCell<Option<selectable::Snapshot>>,
    /// What each `El::on_selection_change` element (by path) last heard.
    #[doc(hidden)] pub sel_heard: selectable::Heard,
    #[doc(hidden)] pub links: links::LinkState,
    /// Multi-click and drag selection state for `text_input`.
    #[doc(hidden)] pub input_click: input_click::InputClick,
    /// Text selection drag-and-drop and external text-drop caret state.
    #[doc(hidden)] pub text_drag: super::drag::TextDragState,
    /// Native touch selection handle drag state (`touch_ui`).
    #[doc(hidden)] pub handle_drag: super::touch_ui::HandleDrag,
    /// Monotonic counter bumped on touch taps / field-menu opens / caret-handle releases so the
    /// touch selection host knows when to show the 4-second caret handle.
    #[doc(hidden)] pub touch_selection_rev: u64,
    /// Sideways scroll of focused single-line fields, in points, keyed by node path.
    #[doc(hidden)] pub input_scroll: HashMap<String, f32>,
    /// Last stamped layout-local caret box for a focused single-line non-secret field.
    single_caret_cache: std::cell::Cell<Option<SingleCaretEntry>>,
    #[cfg(any(test, feature = "test-helpers"))]
    single_caret_stats: std::cell::Cell<(usize, usize, usize)>,
    /// Explicit state machine (`selection::blink`) for focused-caret blinking.
    #[doc(hidden)] pub caret_blink: super::blink::CaretBlink,
    /// The focused field's caret (path, window rect) the next view sees through `Cx::caret`.
    #[doc(hidden)] pub caret: Option<(String, [f32; 4])>,
    /// The last view read the caret, so it re-runs when the caret moves.
    #[doc(hidden)] pub caret_watch: bool,
    /// An edit ran this frame: keep the caret in its scroll viewport after the commit.
    #[doc(hidden)] pub caret_follow: bool,
    /// Snapshot of the focused field before an `El::on_input_key` handler consumed a key; resolved
    /// against the committed tree so edits and caret moves follow the caret without calling
    /// `access` after a handler that may have removed the field.
    #[doc(hidden)] pub caret_follow_check: Option<CaretFollowCheck>,
    /// Pre-reflow snapshot of a visible focused `text_input` caret across width-changing relayouts.
    #[doc(hidden)] pub reflow_caret: Option<reflow::PreReflowCaret>,
    /// The composition `App::on_ime` currently has open.
    app_ime_comp: app_ime::AppComposition,
    /// Node path of the `El::ime_cursor` that opened `app_ime_comp` through a targeted keyboard
    /// session, if any, so a closed session drops only its own abandoned composition.
    #[doc(hidden)] pub app_ime_owner: Option<String>,
    /// Monotonic counter bumped whenever Rune itself finishes an open composition
    /// (`reset_ime == true`), invalidating any in-flight platform input session for that target.
    #[doc(hidden)] pub composition_gen: u64,
    /// The `El::ime_cursor` that has the input method asks for Option as Alt (`El::ime_option_as_alt` / `El::ime_option_as_alt_mode`).
    #[doc(hidden)] pub ime_option_as_alt: crate::OptionAsAlt,
    /// Content purpose hint advertised by the active `El::ime_cursor` (`El::ime_purpose`).
    #[doc(hidden)] pub ime_purpose: crate::ImePurpose,
    /// The shell cancels native composition before enabling the new text focus.
    #[doc(hidden)] pub ime_reset: bool,
    /// The platform opened an active IME composition before its first non-empty preedit string
    /// (for example X11 `ImeEvent::Start` -> `Ime::Preedit("", Some((0, 0)))`), so a focus move
    /// or blur still resets the input method instead of carrying composition into the next field.
    #[doc(hidden)] pub ime_empty_preedit: bool,
    /// A pointer press landed since the last host IME sync, so XKB/host dead-key tracking clears
    /// pending accents even when keyboard focus stayed on the same target.
    #[doc(hidden)] pub dead_key_reset: bool,
    /// A finger tap landed on an editable text field since the host last polled it, so mobile
    /// hosts can re-show a soft keyboard hidden by Back while the field kept focus.
    #[doc(hidden)] pub field_tap: bool,
    /// Whether the most recently dispatched `Action::Paste` was accepted by a handler or field.
    #[cfg(any(target_os = "android", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub last_paste_accepted: bool,
    /// The focused spellchecked field's word at the caret (`spell::pause`).
    #[doc(hidden)] pub spell_watch: Option<crate::spell::pause::Watch>,
    /// Linux's primary selection (`runtime/input/primary_selection.rs`).
    #[cfg(any(target_os = "linux", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub primary: primary_selection::PrimarySelection,
    /// Bounded FIFO paste queue and keystroke ordering barrier (`runtime/input/paste.rs`).
    #[doc(hidden)] pub paste_queue: crate::runtime::input::paste::PasteQueue,
    /// Outbound general clipboard and primary-selection read requests in FIFO order.
    #[doc(hidden)] pub clipboard_read_requests: Vec<crate::ClipboardReadRequest>,
    /// Pending `Tx::read_clipboard` callbacks (`(id, queued, cb)`).
    #[doc(hidden)] pub clipboard_reads: Vec<(u64, bool, crate::el::ReadFn)>,
    /// Pending `Tx::read_primary_selection` callbacks (`(id, queued, cb)`).
    #[doc(hidden)] pub primary_reads: Vec<(u64, bool, crate::el::PrimaryReadFn)>,
    /// Pending `Tx::clipboard_formats` callbacks (`(id, queued, cb)`).
    #[doc(hidden)] pub clipboard_formats_reads: Vec<(u64, bool, crate::el::FormatsFn)>,
    /// Pending `Tx::read_clipboard_format` and `Tx::read_primary_selection_format` callbacks
    /// (`(id, queued, cb)`).
    #[doc(hidden)] pub clipboard_format_reads: Vec<(u64, bool, crate::el::FormatReadFn)>,
    /// Pending `Tx::copy_image_then` callbacks, until the clipboard worker or browser settles.
    #[doc(hidden)] pub copy_image_callbacks: Vec<(u64, crate::el::CopyImageFn)>,
    /// The plain text and pill ranges of this runtime's last copy that held pills, for web
    /// clipboard pastes where the OS worker does not own the pasteboard.
    #[allow(clippy::type_complexity)]
    #[doc(hidden)] pub pill_copy: Option<(rune_core::zeroize::Zeroizing<String>, Vec<(std::ops::Range<usize>, String)>)>,
    #[doc(hidden)] pub next_clipboard_read: u64,
    #[doc(hidden)] pub clear_secret_request: bool,
    /// Per-runtime kill buffer populated by platform line/word kill commands (`Ctrl+K`, `Ctrl+W`,
    /// `Option+D`, `deleteToEndOfLine:`, etc.) and inserted by `yank:` (`Ctrl+Y`). Yanking into a
    /// secure field inserts the buffer (matching paste), while deletions in a secure field never
    /// record into it; zeroized on drop.
    #[doc(hidden)] pub kill_buffer: rune_core::zeroize::Zeroizing<String>,
    /// Temporary `InputCause` override for secure-field IME commits routed as `Key::Text`.
    #[doc(hidden)] pub key_cause_override: Option<crate::InputCause>,
    #[doc(hidden)] pub pending_period_space: Option<crate::runtime::input::keys::smart_period::PendingPeriodSpace>,
    /// `Runtime::use_clipboard`: a test clipboard that replaces the OS one.
    clipboard: Option<crate::clipboard::MemoryClipboard>,
    /// Scratch runtimes leave the thread-local `InputSpec` pool untouched on drop.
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
    #[doc(hidden)] pub fn rest(&mut self) {
        crate::el::InputSpec::clear_pool();
        crate::runtime::rest::shrink_map(&mut self.input_scroll, 16);
        self.single_caret_cache.set(None);
        self.reflow_caret = None;
        self.pending_period_space = None;
        self.sel_heard.rest();
    }

    // Single-caller constructor for `RuntimeCore::new`; inlined so it stays in its caller's
    // codegen unit instead of shifting partitioning and dropping inlining in the paint walk.
    #[inline]
    #[doc(hidden)] pub fn new() -> Self {
        Self {
            selectable: Default::default(),
            sel_snapshot: Default::default(),
            sel_heard: Default::default(),
            links: Default::default(),
            input_click: Default::default(),
            text_drag: Default::default(),
            handle_drag: Default::default(),
            touch_selection_rev: 0,
            input_scroll: HashMap::default(),
            single_caret_cache: std::cell::Cell::new(None),
            #[cfg(any(test, feature = "test-helpers"))]
            single_caret_stats: std::cell::Cell::new((0, 0, 0)),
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
            #[cfg(any(target_os = "android", any(test, feature = "test-helpers")))]
            last_paste_accepted: false,
            spell_watch: None,
            #[cfg(any(target_os = "linux", any(test, feature = "test-helpers")))]
            primary: Default::default(),
            paste_queue: crate::runtime::input::paste::PasteQueue::default(),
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
            pending_period_space: None,
            clipboard: None,
            preserve_shared_input_pool: false,
        }
    }

    #[inline]
    #[doc(hidden)] pub fn set_preserve_shared_input_pool(&mut self, preserve: bool) {
        self.preserve_shared_input_pool = preserve;
    }

    #[inline]
    #[doc(hidden)] pub fn app_ime_composing(&self) -> bool {
        self.app_ime_comp.composing()
    }

    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn app_preedit(&self) -> Option<&str> {
        self.app_ime_comp.preedit()
    }

    #[inline]
    #[cfg_attr(not(any(target_os = "ios", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn caret_rect(&self) -> Option<[f32; 4]> {
        self.caret.as_ref().map(|(_, r)| *r)
    }

    #[inline]
    #[doc(hidden)] pub fn step_app_ime(&mut self, ev: &Ime) -> crate::machine::Effects<app_ime::AppImeEffect> {
        self.app_ime_comp.step(ev)
    }

    #[inline]
    #[doc(hidden)] pub fn take_app_ime_composing(&mut self) -> Option<String> {
        self.app_ime_comp.take_composing()
    }

    #[inline]
    #[doc(hidden)] pub fn clipboard(&self) -> Option<&crate::clipboard::MemoryClipboard> {
        self.clipboard.as_ref()
    }

    #[inline]
    #[doc(hidden)] pub fn has_clipboard(&self) -> bool {
        self.clipboard.is_some()
    }

    #[inline]
    #[doc(hidden)] pub fn set_clipboard(&mut self, clipboard: crate::clipboard::MemoryClipboard) {
        self.clipboard = Some(clipboard);
    }

    #[inline]
    #[doc(hidden)] pub fn single_line_scroll(&self, path: &str) -> f32 {
        self.input_scroll.get(path).copied().unwrap_or(0.0)
    }

    #[inline]
    #[doc(hidden)] pub fn clear_single_caret_cache(&self) {
        self.single_caret_cache.set(None);
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn take_single_caret_stats(&self) -> (usize, usize, usize) {
        self.single_caret_stats.replace((0, 0, 0))
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn has_single_caret_cache(&self) -> bool {
        self.single_caret_cache.get().is_some()
    }

    /// Layout-local caret box for `laid` at display byte `byte`, reusing the stamped
    /// single-line cache entry for focused, non-secret, non-redacted single-line inputs.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn single_line_caret_box(
        &self,
        text: &crate::text::TextSystem,
        laid: &crate::text::TextLayout,
        inp: &crate::el::InputSpec,
        redacted: bool,
        byte: usize,
        side: crate::text::Affinity,
        size: f32,
    ) -> crate::text::BoundingBox {
        if inp.single_line
            && inp.edit.focused
            && !inp.edit.is_secure()
            && !redacted
            && let Some(rc) = laid.single()
            && let Some(layout_id) = text.layout_id(rc).and_then(std::num::NonZeroU64::new)
        {
            let key_side = if rc.len() <= 1 { crate::text::Affinity::Downstream } else { side };
            let size_bits = size.to_bits();
            if let Some(entry) = self.single_caret_cache.get()
                && entry.layout_id == layout_id
                && entry.byte == byte
                && entry.side == key_side
                && entry.size_bits == size_bits
            {
                #[cfg(any(test, feature = "test-helpers"))]
                {
                    let (h, m, b) = self.single_caret_stats.get();
                    self.single_caret_stats.set((h + 1, m, b));
                }
                let [x0, y0, x1, y1] = entry.bb;
                return crate::text::BoundingBox::new(x0, y0, x1, y1);
            }
            let bb = laid.view().caret(byte, side, size);
            self.single_caret_cache.set(Some(SingleCaretEntry {
                layout_id,
                byte,
                side: key_side,
                size_bits,
                bb: [bb.x0, bb.y0, bb.x1, bb.y1],
            }));
            #[cfg(any(test, feature = "test-helpers"))]
            {
                let (h, m, b) = self.single_caret_stats.get();
                self.single_caret_stats.set((h, m + 1, b));
            }
            return bb;
        }
        #[cfg(any(test, feature = "test-helpers"))]
        {
            let (h, m, b) = self.single_caret_stats.get();
            self.single_caret_stats.set((h, m, b + 1));
        }
        laid.view().caret(byte, side, size)
    }

    #[inline]
    #[doc(hidden)] pub fn set_caret_if_moved(&mut self, next: Option<(&str, [f32; 4])>) -> bool {
        let same = match (&self.caret, next) {
            (Some((path, rect)), Some((next_path, r))) => path.as_str() == next_path && *rect == r,
            (None, None) => true,
            _ => false,
        };
        if same { return false; }
        self.caret = next.map(|(path, r)| (path.to_owned(), r));
        true
    }

    #[inline]
    fn mark_read_queued<F>(entries: &mut [(u64, bool, F)], id: u64) -> bool {
        let Some((_, queued, _)) = entries.iter_mut().find(|(entry_id, _, _)| *entry_id == id) else {
            return false;
        };
        if *queued {
            return false;
        }
        *queued = true;
        true
    }

    #[inline]
    #[doc(hidden)] pub fn mark_clipboard_read_queued(&mut self, id: u64) -> bool {
        Self::mark_read_queued(&mut self.clipboard_reads, id)
    }

    #[inline]
    #[doc(hidden)] pub fn mark_primary_read_queued(&mut self, id: u64) -> bool {
        Self::mark_read_queued(&mut self.primary_reads, id)
    }

    #[inline]
    #[doc(hidden)] pub fn mark_clipboard_formats_read_queued(&mut self, id: u64) -> bool {
        Self::mark_read_queued(&mut self.clipboard_formats_reads, id)
    }

    #[inline]
    #[doc(hidden)] pub fn mark_clipboard_format_read_queued(&mut self, id: u64) -> bool {
        Self::mark_read_queued(&mut self.clipboard_format_reads, id)
    }

    #[inline]
    #[doc(hidden)] pub fn take_clipboard_read(&mut self, id: u64) -> Option<crate::el::ReadFn> {
        let i = self.clipboard_reads.iter().position(|(read, _, _)| *read == id)?;
        Some(self.clipboard_reads.remove(i).2)
    }

    #[inline]
    #[doc(hidden)] pub fn take_primary_read(&mut self, id: u64) -> Option<crate::el::PrimaryReadFn> {
        let i = self.primary_reads.iter().position(|(read, _, _)| *read == id)?;
        Some(self.primary_reads.remove(i).2)
    }

    #[inline]
    #[doc(hidden)] pub fn take_clipboard_formats_read(&mut self, id: u64) -> Option<crate::el::FormatsFn> {
        let i = self.clipboard_formats_reads.iter().position(|(read, _, _)| *read == id)?;
        Some(self.clipboard_formats_reads.remove(i).2)
    }

    #[inline]
    #[doc(hidden)] pub fn take_clipboard_format_read(&mut self, id: u64) -> Option<crate::el::FormatReadFn> {
        let i = self.clipboard_format_reads.iter().position(|(read, _, _)| *read == id)?;
        Some(self.clipboard_format_reads.remove(i).2)
    }

    #[inline]
    #[doc(hidden)] pub fn take_copy_image_callback(&mut self, id: u64) -> Option<crate::el::CopyImageFn> {
        let i = self.copy_image_callbacks.iter().position(|(k, _)| *k == id)?;
        Some(self.copy_image_callbacks.remove(i).1)
    }

    #[inline]
    #[doc(hidden)] pub fn has_pill_copy_matching(&self, text: &str, html: &str) -> bool {
        self.pill_copy.as_ref().is_some_and(|(t, pills)| {
            t.as_str() == text && {
                let frag = crate::TextEdit::from_html(html);
                frag.pills().count() == pills.len()
                    && frag.pills().zip(pills).all(|((r1, id1), (r2, id2))| r1 == *r2 && id1 == id2)
            }
        })
    }

    #[inline]
    #[doc(hidden)] pub fn set_shift(&mut self, shift: bool) {
        self.selectable.shift = shift;
    }

    #[inline]
    #[doc(hidden)] pub fn shift(&self) -> bool {
        self.selectable.shift
    }

    #[inline]
    #[doc(hidden)] pub fn bump_touch_selection_rev(&mut self) {
        self.touch_selection_rev = self.touch_selection_rev.wrapping_add(1);
    }
}

impl RuntimeCore {
    /// Any vertical shift from ancestor growth rows whose presented height has not settled to layout.
    #[doc(hidden)] pub fn stack_row_dy(&self, nodes: &[Node], i: usize) -> f32 {
        let mut dy = 0.0;
        let applied = std::ptr::eq(nodes, self.tree.nodes.as_slice());
        for r in std::iter::successors(Some(i), |&p| nodes[p].parent().filter(|_| nodes[p].above.is_none())) {
            let Some(c) = nodes[r].parent().filter(|&c| nodes[c].growth.is_some()) else { continue };
            let Some(stack) = self.motion.stacks.get(&nodes[c].id) else { continue };
            if !nodes[r].in_flow() {
                continue;
            }
            let rid = nodes[r].id;
            if applied {
                if let Some(&top) = stack.tops.get(&rid)
                    && let Some(presented) = stack.presented_row_top(&stack.order, &self.motion.grows, rid)
                {
                    dy += (presented - f64::from(top)) as f32;
                }
            } else if stack.moving {
                for j in (c + 1..r).filter(|&j| nodes[j].parent() == Some(c) && nodes[j].in_flow()) {
                    if let Some(g) = self.motion.grows.get(&nodes[j].id) {
                        dy += (g.h - self.node_h(&nodes[j])) + stack.row_margin_delta(&nodes[j].id, g.h);
                    }
                }
                if let Some(g) = self.motion.grows.get(&rid)
                    && !stack.margins.is_empty()
                    && let Some(m) = stack.margins.get(&rid)
                {
                    dy += m.effective(g.h).0 - m.top;
                }
            }
        }
        dy
    }

    #[inline]
    fn node_redacted(&self, nodes: &[Node], i: usize, spec: &crate::el::TextSpec) -> bool {
        spec.redacted
            || if std::ptr::eq(nodes, self.tree.nodes.as_slice()) {
                self.tree.node_is_secure(i)
            } else {
                types::TreeState::node_is_secure_in(nodes, i)
            }
    }

    /// Text origin `[x, y]` in window points for text field `i` (focused or not) at its laid-out place,
    /// after scrolling, sticky shifts, growth stack deltas and single-line horizontal scroll.
    #[doc(hidden)] pub fn field_text_origin(
        &self,
        nodes: &[Node],
        i: usize,
        inp: &crate::el::InputSpec,
        spec: &crate::el::TextSpec,
        laid: &crate::text::TextLayout,
    ) -> [f32; 2] {
        let n = &nodes[i];
        let layout = laid.view();
        let s = self.env.scale;
        let t = sticky::anchored_target(nodes, self.geom(), &self.scroll.scrolls, &self.commit.virtuals, i, self.viewport, self.anchor_window_bounds(false));
        let y = t[1] + self.stack_row_dy(nodes, i);
        let tw = text_width(layout.full_width()) / s;
        let ins = self.node_inset(n);
        let (x0, x1) = (t[0] + ins[0], t[2] - ins[2]);
        let (y0, y1) = (y + ins[1], y + (t[3] - t[1]) - ins[3]);
        let mut x = text_x_flow(spec, x0, x1, tw, layout, 1.0 / s);
        if inp.single_line && (laid.single().is_some() || laid.custom().is_some()) {
            let prev = self.edit.single_line_scroll(&n.path);
            let redacted = self.node_redacted(nodes, i, spec);
            x -= single_line_offset(prev, inp, spec.display_str(Some(inp)), laid, redacted, &self.text, &self.edit, s, (x1 - x0) * s) / s;
        }
        [x, text_y(spec, y0, y1, text_height(spec, layout, s) / s)]
    }

    /// Node `i`'s caret line `[x, y, w, h]` in window points at its laid-out place, after
    /// scrolling and sticky shifts, if it is a focused text field or holds the caret of a focused
    /// `El::caret_browsing(true)` selectable text or selection group.
    #[doc(hidden)] pub fn caret_rect(&self, nodes: &[Node], i: usize) -> Option<[f32; 4]> {
        let n = &nodes[i];
        if let Some(inp) = n.input.as_ref() {
            if !inp.edit.focused { return None; }
            let spec = n.text()?;
            let display_caret = caret_index(&inp.edit, spec.display_str(Some(inp)));
            return self.input_caret_rect_for(nodes, i, inp, spec, display_caret, inp.edit.affinity);
        }
        let (fi, byte, affinity) = self.caret_browse_focus_in(nodes)?;
        if fi != i { return None; }
        self.caret_browse_node_rect(nodes, i, byte, affinity)
    }

    /// Drops `keep_on_screen` and pending reveal requests only on scroll viewports enclosing the
    /// focused editor or caret-browse target, preserving holds on sibling viewports.
    #[doc(hidden)] pub fn drop_caret_scroll_holds(&mut self) {
        if self.scroll.requests.is_empty() && !self.scroll.scoped_anchors_skipped {
            return;
        }
        let target_idx = self
            .caret_browse_focus_in(&self.tree.nodes)
            .map(|(fi, _, _)| fi)
            .or_else(|| self.focused_index())
            .or_else(|| self.selectable_focus_mounted().map(|(fi, _, _)| fi));
        if let Some(i) = target_idx {
            let mut cur = Some(i);
            while let Some(v) = cur.and_then(|p| self.tree.node(p).parent().filter(|_| self.tree.node(p).above.is_none())) {
                cur = Some(v);
                if self.tree.node(v).scroll.is_some() {
                    self.scroll.cancel_viewport(&self.tree.built_ids, &self.tree.node(v).path, Some(self.tree.node(v).id));
                }
            }
            return;
        }
        if let Some(path) = self.kbd.focus.owned().filter(|p| self.commit.virtual_inputs.contains_key(p)) {
            for (vl_path, v) in &self.commit.virtuals {
                if element_path::in_scope(&path, Some(vl_path)) {
                    let id = self.tree.path_ids.get(v.scroll_path.as_str()).copied();
                    self.scroll.cancel_viewport(&self.tree.built_ids, &v.scroll_path, id);
                }
            }
        }
    }

    /// After an edit (or focus gain with `El::reveal_caret_on_focus(true)`), scrolls the focused
    /// field's enclosing scroll viewports on each axis just far enough to show the caret line, as
    /// a browser does for a textarea, leaving each viewport's `El::scroll_margin` like CSS
    /// `scroll-padding`.
    #[doc(hidden)] pub fn follow_caret(&mut self, app: &mut dyn AppDriver) {
        if self.focused_index().is_none()
            && let Some(path) = self.kbd.focus.owned().filter(|p| self.commit.virtual_inputs.contains_key(p))
        {
            self.reveal_row(app, &ScrollReveal::into_view(None, path), true, &[]);
            self.step_scroll(0.0);
        }
        if self.tree.has_released_text_layouts
            && let Some((fi, _, _)) = self.caret_browse_focus_in(&self.tree.nodes).or_else(|| self.selectable_focus_mounted())
        {
            self.ensure_text_layout(fi);
        }
        let follow_target = |rt: &Self| -> Option<(usize, [f32; 4])> {
            if let Some((fi, byte, affinity)) = rt.caret_browse_focus_in(&rt.tree.nodes) {
                return rt.caret_browse_node_rect(&rt.tree.nodes, fi, byte, affinity).map(|r| (fi, r));
            }
            if let Some(i) = rt.focused_index()
                && let Some(r) = rt.caret_rect(&rt.tree.nodes, i)
            {
                return Some((i, r));
            }
            let (fi, byte, affinity) = rt.selectable_focus_mounted()?;
            rt.caret_browse_node_rect(&rt.tree.nodes, fi, byte, affinity).map(|r| (fi, r))
        };
        let Some((i, mut r)) = follow_target(self) else { return };
        let mut scrolled = false;
        let mut scroll_mutated = false;
        for horizontal in [false, true] {
            let mut cur = Some(i);
            while let Some(v) = cur.and_then(|p| self.tree.node(p).parent().filter(|_| self.tree.node(p).above.is_none())) {
                cur = Some(v);
                if !(self.tree.node(v).scroll.is_some() && self.tree.node(v).scroll_axes.has(horizontal)) {
                    continue;
                }
                if scroll_mutated {
                    let Some((_, next_r)) = follow_target(self) else { return };
                    r = next_r;
                    scroll_mutated = false;
                }
                let a = usize::from(!horizontal);
                let sd = scrolled_delta_f64(&self.tree.nodes, &self.scroll.scrolls, &self.commit.virtuals, v);
                let vt = self.node_target(v);
                let mut start = (f64::from(vt[a]) + sd[a]) as f32;
                let mut end = start + (vt[a + 2] - vt[a]);
                if !horizontal {
                    let (clipped_start, clipped_end) = self.clip_visible_y(f64::from(start), f64::from(end));
                    start = clipped_start as f32;
                    end = clipped_end as f32;
                }
                let view = f64::from(end - start);
                let (at, len) = (f64::from(r[a] - start), f64::from(r[a + 2]));
                let margin = f64::from(self.tree.node(v).scroll_edges.margin);
                let delta = scroll_edge::reveal(0.0, at, len, view, margin);
                if delta == 0.0 { continue; }
                let id = self.tree.node(v).id;
                let stick = self.tree.node(v).scroll.is_some_and(|s| s.stick_bottom);
                let Some((cur, max, raw, rtl)) = self.scroll.scrolls.get(&id).map(|st| {
                    if horizontal {
                        let raw = (st.x.offset + st.x.toward(-delta)).clamp(0.0, st.x.max);
                        (st.x.offset, st.x.max, raw, st.x.flow == crate::el::Flow::Rtl)
                    } else {
                        let raw = (st.offset + delta).clamp(0.0, st.max);
                        (st.offset, st.max, raw, false)
                    }
                }) else { continue };
                let target = if (raw - cur).abs() > 1e-6 {
                    let eff_margin = margin.min(((view - len) / 2.0).max(0.0));
                    let (vis_lo, vis_hi) = if horizontal && rtl {
                        (cur - at + eff_margin, cur + view - at - len - eff_margin)
                    } else {
                        (cur + at + len + eff_margin - view, cur + at - eff_margin)
                    };
                    self.snap_reveal_target(v, horizontal, raw, (vis_lo, vis_hi), max)
                } else {
                    cur
                };
                let Some(st) = self.scroll.scrolls.get_mut(&id) else { continue };
                let moved = if horizontal {
                    let before = st.x.offset;
                    st.x.offset = target;
                    st.x.motion = XMotion::Rest;
                    (st.x.offset - before).abs() > 1e-6
                } else {
                    let before = st.offset;
                    st.drop_slack_away_from_end(target);
                    st.offset = target;
                    st.land(stick);
                    let m = (st.offset - before).abs() > 1e-6;
                    scrolled |= m;
                    m
                };
                st.moved();
                if moved { st.note_source(crate::ScrollSource::Programmatic); }
                scroll_mutated = true;
            }
        }
        if scrolled && self.virtual_window_changed() {
            self.commit_virtual_scroll(app, &Tx::default());
            self.step_scroll(0.0);
        }
    }

    /// Updates the visible vertical band of the host's visual viewport in window points (or `None`
    /// when the full layout viewport is visible) so `follow_caret` and scroll reveals keep targets
    /// clear of an on-screen keyboard without resizing the layout viewport.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn set_visual_viewport_y(&mut self, band: Option<(f32, f32)>) {
        if self.host.visual_viewport_y != band {
            self.host.visual_viewport_y = band;
            if self.commit.window_size_read().both() {
                self.commit.dirty = true;
            } else if self.tree.has_above {
                self.commit.relayout = true;
            }
        }
    }

    /// Requests `follow_caret` on the next frame so an already-focused field scrolls into the
    /// visible band after an on-screen keyboard shrinks the visual viewport.
    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub fn request_caret_follow(&mut self) {
        self.edit.caret_follow = true;
    }

    /// Promotes a pending `El::on_input_key` snapshot into `caret_follow` when the committed tree's
    /// focused field is still the same field and its text or caret changed.
    #[doc(hidden)] pub fn resolve_caret_follow(&mut self) {
        let Some(check) = self.edit.caret_follow_check.take() else { return };
        if let Some(path) = self.kbd.focus.path()
            && let Some(input) = self.focused_input()
            && check.changed(path, &input.edit)
        {
            self.edit.caret_follow = true;
        }
    }

    /// Refreshes the caret the next view sees from `nodes` (the current frame's when `None`).
    /// Returns whether it moved.
    #[doc(hidden)] pub fn caret_moved(&mut self, nodes: Option<&[Node]>) -> bool {
        let nodes = nodes.unwrap_or(&self.tree.nodes);
        let next = nodes.iter().position(|n| n.input.as_ref().is_some_and(|inp| inp.edit.focused))
            .or_else(|| self.caret_browse_focus_in(nodes).map(|(fi, _, _)| fi))
            .and_then(|i| Some((i, self.caret_rect(nodes, i)?)));
        let next = next.map(|(i, r)| (nodes[i].path.as_str(), r));
        self.edit.set_caret_if_moved(next)
    }

    #[inline]
    #[doc(hidden)] pub fn use_clipboard(&mut self, clipboard: &crate::clipboard::MemoryClipboard) {
        crate::runtime::api::clipboard::memory::register();
        self.edit.set_clipboard(clipboard.clone());
    }

    #[inline]
    #[doc(hidden)] pub fn has_memory_clipboard(&self) -> bool {
        self.edit.has_clipboard()
    }

    #[inline]
    #[doc(hidden)] pub fn memory_clipboard(&self) -> Option<&crate::clipboard::MemoryClipboard> {
        self.edit.clipboard()
    }

    /// Whether this runtime has any queued or in-flight clipboard write, clear, paste, or async
    /// read/format callback that has not yet settled.
    #[cfg_attr(
        any(
            target_arch = "wasm32",
            not(any(feature = "tooling", feature = "devtools", feature = "hot", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))
        ),
        allow(dead_code)
    )]
    #[inline]
    #[doc(hidden)] pub fn has_pending_clipboard(&self) -> bool {
        self.copy_request.is_some()
            || self.edit.clear_secret_request
            || !self.edit.clipboard_read_requests.is_empty()
            || self.edit.paste_queue.has_pending()
            || !self.edit.clipboard_reads.is_empty()
            || !self.edit.primary_reads.is_empty()
            || !self.edit.clipboard_formats_reads.is_empty()
            || !self.edit.clipboard_format_reads.is_empty()
            || !self.edit.copy_image_callbacks.is_empty()
    }

    /// Takes and clears outbound general clipboard and primary-selection read requests in FIFO
    /// order without copying or reallocating.
    #[inline]
    #[doc(hidden)] pub fn take_clipboard_read_requests(&mut self) -> Vec<crate::ClipboardReadRequest> {
        std::mem::take(&mut self.edit.clipboard_read_requests)
    }

    /// Drains pending clipboard clear/read queues without copying or reallocating.
    #[inline]
    #[doc(hidden)] pub fn take_clipboard_requests(&mut self) -> PendingClipboardRequests {
        PendingClipboardRequests {
            clear_secret: std::mem::take(&mut self.edit.clear_secret_request),
            pastes: self.edit.paste_queue.take_outbound(),
            reads: self.take_clipboard_read_requests(),
        }
    }

    #[cfg(any(target_os = "linux", all(any(test, feature = "test-helpers"), not(target_arch = "wasm32"))))]
    #[inline]
    #[doc(hidden)] pub fn primary_selection_wanted(&self) -> bool {
        self.edit.primary.wanted
    }

    #[cfg(target_os = "linux")]
    #[inline]
    #[doc(hidden)] pub fn primary_selection_mut(&mut self) -> &mut primary_selection::PrimarySelection {
        &mut self.edit.primary
    }
}

/// Pending clipboard clear and read requests drained by a clipboard backend in one step.
#[doc(hidden)] pub struct PendingClipboardRequests {
    #[doc(hidden)] pub clear_secret: bool,
    #[doc(hidden)] pub pastes: Vec<crate::runtime::input::paste::PasteRequest>,
    #[doc(hidden)] pub reads: Vec<crate::ClipboardReadRequest>,
}
