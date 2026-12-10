//! Compact metadata retained per sent AccessKit node (`A11yTree::sent`).
//!
//! AccessKit's platform adapter already owns the full `accesskit::Node` tree (labels, values,
//! per-character cluster/position/width vectors). Retaining only structural children, bounds,
//! rare scroll-rebuild/live metadata, and a 128-bit content fingerprint avoids duplicating every
//! node's heap payloads on the Rune side while preserving exact diffing and scroll updates.

use std::hash::Hasher;

use accesskit::{
    Action, Affine, Color, ListStyle, Node as AkNode, NodeId as AkId, Rect as AkRect, Role,
    TextDecoration, TextSelection,
};
use rustc_hash::FxHasher;

use super::super::key_index::NodeIx;

/// Rare metadata stored out-of-line so leaf and static nodes keep a compact inline footprint.
#[derive(Clone, Debug, PartialEq)]
struct SentRare {
    transform: Option<Affine>,
    text_selection: Option<TextSelection>,
    live_sig: u64,
    size_of_set: Option<NodeIx>,
    position_in_set: Option<NodeIx>,
    row_count: Option<NodeIx>,
    row_index: Option<NodeIx>,
    list_style: Option<ListStyle>,
    has_live_sig: bool,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<SentRare>() <= 128);

impl SentRare {
    const EMPTY: Self = Self {
        transform: None,
        text_selection: None,
        live_sig: 0,
        size_of_set: None,
        position_in_set: None,
        row_count: None,
        row_index: None,
        list_style: None,
        has_live_sig: false,
    };

    #[inline]
    fn build(live_sig: Option<u64>, node: &AkNode) -> Self {
        let (has_live_sig, live_sig) = match live_sig {
            Some(s) => (true, s),
            None => (false, 0),
        };
        Self {
            transform: node.transform().copied(),
            text_selection: node.text_selection().copied(),
            live_sig,
            size_of_set: node.size_of_set().and_then(NodeIx::from_usize),
            position_in_set: node.position_in_set().and_then(NodeIx::from_usize),
            row_count: node.row_count().and_then(NodeIx::from_usize),
            row_index: node.row_index().and_then(NodeIx::from_usize),
            list_style: node.list_style(),
            has_live_sig,
        }
    }

    #[inline]
    fn from_node(live_sig: Option<u64>, node: &AkNode) -> Option<Box<Self>> {
        let rare = Self::build(live_sig, node);
        (!rare.is_empty()).then(|| Box::new(rare))
    }

    #[inline]
    fn is_empty(&self) -> bool {
        !self.has_live_sig
            && self.transform.is_none()
            && self.size_of_set.is_none()
            && self.position_in_set.is_none()
            && self.list_style.is_none()
            && self.row_count.is_none()
            && self.row_index.is_none()
            && self.text_selection.is_none()
    }
}

/// Compact per-node metadata stored in [`super::A11yTree::sent`].
pub(super) struct Sent {
    pub(super) print: u64,
    pub(super) content_hash: [u64; 2],
    children: Box<[AkId]>,
    bounds: AkRect,
    rare: Option<Box<SentRare>>,
    pub(super) pass: u32,
    role: Role,
    has_bounds: bool,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Sent>() <= 88);

impl Sent {
    #[inline]
    pub(super) fn from_node(print: u64, pass: u32, live_sig: Option<u64>, node: &AkNode) -> Self {
        Self::from_node_hashed(print, pass, live_sig, node, hash_node(node))
    }

    #[inline]
    pub(super) fn from_node_hashed(
        print: u64,
        pass: u32,
        live_sig: Option<u64>,
        node: &AkNode,
        content_hash: [u64; 2],
    ) -> Self {
        let (has_bounds, bounds) = match node.bounds() {
            Some(b) => (true, b),
            None => (false, AkRect::default()),
        };
        Self {
            print,
            content_hash,
            children: node.children().into(),
            bounds,
            rare: SentRare::from_node(live_sig, node),
            pass,
            role: node.role(),
            has_bounds,
        }
    }

    #[inline]
    pub(super) fn update_from_node(&mut self, print: u64, pass: u32, node: &AkNode) {
        self.update_from_node_hashed(print, pass, node, hash_node(node));
    }

    #[inline]
    pub(super) fn update_from_node_hashed(
        &mut self,
        print: u64,
        pass: u32,
        node: &AkNode,
        content_hash: [u64; 2],
    ) {
        let live_sig = self.live_sig();
        self.print = print;
        self.pass = pass;
        self.content_hash = content_hash;
        self.role = node.role();
        if self.children.as_ref() != node.children() {
            self.children = node.children().into();
        }
        match node.bounds() {
            Some(b) => {
                self.has_bounds = true;
                self.bounds = b;
            }
            None => {
                self.has_bounds = false;
                self.bounds = AkRect::default();
            }
        }
        let next_rare = SentRare::build(live_sig, node);
        if next_rare.is_empty() {
            self.rare = None;
        } else if let Some(existing) = self.rare.as_mut() {
            **existing = next_rare;
        } else {
            self.rare = Some(Box::new(next_rare));
        }
    }

    #[inline]
    pub(super) fn children(&self) -> &[AkId] {
        &self.children
    }

    #[inline]
    pub(super) fn bounds(&self) -> Option<AkRect> {
        self.has_bounds.then_some(self.bounds)
    }

    #[inline]
    pub(super) fn role(&self) -> Role {
        self.role
    }

    #[inline]
    pub(super) fn transform(&self) -> Option<&Affine> {
        self.rare.as_deref().and_then(|r| r.transform.as_ref())
    }

    #[inline]
    pub(super) fn live_sig(&self) -> Option<u64> {
        self.rare
            .as_deref()
            .and_then(|r| r.has_live_sig.then_some(r.live_sig))
    }

    #[inline]
    pub(super) fn set_live_sig(&mut self, sig: Option<u64>) {
        match sig {
            Some(s) => {
                let rare = self.rare.get_or_insert_with(|| Box::new(SentRare::EMPTY));
                rare.live_sig = s;
                rare.has_live_sig = true;
            }
            None => {
                if let Some(rare) = self.rare.as_mut() {
                    rare.live_sig = 0;
                    rare.has_live_sig = false;
                    if rare.is_empty() {
                        self.rare = None;
                    }
                }
            }
        }
    }

    #[inline]
    pub(super) fn text_selection(&self) -> Option<&TextSelection> {
        self.rare.as_deref().and_then(|r| r.text_selection.as_ref())
    }

    /// Re-attaches walk-derived set/table/selection attributes onto a rebuilt element node.
    #[inline]
    pub(super) fn apply_scroll_attrs(&self, built: &mut AkNode) {
        if let Some(r) = self.rare.as_deref() {
            if let Some(size) = r.size_of_set {
                built.set_size_of_set(size.get());
            }
            if let Some(pos) = r.position_in_set {
                built.set_position_in_set(pos.get());
            }
            if let Some(ls) = r.list_style {
                built.set_list_style(ls);
            }
            if let Some(rows) = r.row_count {
                built.set_row_count(rows.get());
            }
            if let Some(row) = r.row_index {
                built.set_row_index(row.get());
            }
            if built.text_selection().is_none()
                && let Some(sel) = r.text_selection
            {
                built.set_text_selection(sel);
            }
        }
    }

    /// Re-attaches retained children and walk-derived attributes onto a rebuilt element node.
    #[inline]
    pub(super) fn apply_scroll_extras(&self, built: &mut AkNode) {
        built.set_children(self.children.to_vec());
        self.apply_scroll_attrs(built);
    }

    /// Heap bytes owned by this compact record (excluding the enclosing `HashMap` table slot).
    #[inline]
    pub(super) fn heap_bytes(&self) -> usize {
        self.children
            .len()
            .saturating_mul(std::mem::size_of::<AkId>())
            .saturating_add(if self.rare.is_some() {
                std::mem::size_of::<SentRare>()
            } else {
                0
            })
    }

    #[cfg(test)]
    #[inline]
    pub(super) fn matches_node(&self, node: &AkNode) -> bool {
        self.content_hash == hash_node(node)
    }

    #[cfg(test)]
    #[inline]
    pub(super) fn rare_ptr(&self) -> Option<*const ()> {
        self.rare
            .as_deref()
            .map(|r| std::ptr::from_ref(r).cast::<()>())
    }

    #[cfg(test)]
    pub(super) const fn rare_size() -> usize {
        std::mem::size_of::<SentRare>()
    }
}

const ALL_ACTIONS: [Action; 22] = [
    Action::Click,
    Action::Focus,
    Action::Blur,
    Action::Collapse,
    Action::Expand,
    Action::CustomAction,
    Action::Decrement,
    Action::Increment,
    Action::HideTooltip,
    Action::ShowTooltip,
    Action::ReplaceSelectedText,
    Action::ScrollDown,
    Action::ScrollLeft,
    Action::ScrollRight,
    Action::ScrollUp,
    Action::ScrollIntoView,
    Action::ScrollToPoint,
    Action::SetScrollOffset,
    Action::SetTextSelection,
    Action::SetSequentialFocusNavigationStartingPoint,
    Action::SetValue,
    Action::ShowContextMenu,
];

/// Two-lane 128-bit streaming fingerprint combining `FxHasher` with an independent SplitMix64-mixed
/// lane for zero-allocation diffing across `accesskit::Node` snapshots.
struct DualHasher {
    a: FxHasher,
    b: u64,
}

impl DualHasher {
    #[inline]
    fn new() -> Self {
        Self {
            a: FxHasher::default(),
            b: 0x9e37_79b9_7f4a_7c15,
        }
    }

    #[inline]
    fn mix_b(&mut self, v: u64) {
        self.b = (self.b.rotate_left(27) ^ v).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    }

    #[inline]
    fn write_u8(&mut self, v: u8) {
        self.a.write_u8(v);
        self.mix_b(u64::from(v) ^ 0x100);
    }

    #[inline]
    fn write_u32(&mut self, v: u32) {
        self.a.write_u32(v);
        self.mix_b(u64::from(v));
    }

    #[inline]
    fn write_u64(&mut self, v: u64) {
        self.a.write_u64(v);
        self.mix_b(v);
    }

    #[inline]
    fn write_usize(&mut self, v: usize) {
        let v = v as u64;
        self.a.write_u64(v);
        self.mix_b(v);
    }

    #[inline]
    fn write_bytes(&mut self, bytes: &[u8]) {
        self.write_usize(bytes.len());
        self.a.write(bytes);
        let mut chunks = bytes.chunks_exact(8);
        for chunk in &mut chunks {
            self.mix_b(u64::from_le_bytes([
                chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
            ]));
        }
        let rem = chunks.remainder();
        if !rem.is_empty() {
            let mut tail = 0u64;
            for (i, &byte) in rem.iter().enumerate() {
                tail |= u64::from(byte) << (i * 8);
            }
            self.mix_b(tail);
        }
    }

    #[inline]
    fn write_ids(&mut self, ids: &[AkId]) {
        self.write_usize(ids.len());
        for id in ids {
            self.write_u64(id.0);
        }
    }

    #[inline]
    fn write_opt_id(&mut self, id: Option<AkId>) {
        match id {
            Some(id) => {
                self.write_u8(1);
                self.write_u64(id.0);
            }
            None => self.write_u8(0),
        }
    }

    #[inline]
    fn write_opt_str(&mut self, s: Option<&str>) {
        match s {
            Some(s) => {
                self.write_u8(1);
                self.write_bytes(s.as_bytes());
            }
            None => self.write_u8(0),
        }
    }

    #[inline]
    fn write_opt_f64(&mut self, v: Option<f64>) {
        match v {
            Some(v) => {
                self.write_u8(1);
                self.write_u64(canon_f64(v));
            }
            None => self.write_u8(0),
        }
    }

    #[inline]
    fn write_opt_f32(&mut self, v: Option<f32>) {
        match v {
            Some(v) => {
                self.write_u8(1);
                self.write_u32(canon_f32(v));
            }
            None => self.write_u8(0),
        }
    }

    #[inline]
    fn write_opt_usize(&mut self, v: Option<usize>) {
        match v {
            Some(v) => {
                self.write_u8(1);
                self.write_usize(v);
            }
            None => self.write_u8(0),
        }
    }

    #[inline]
    fn write_opt_color(&mut self, c: Option<Color>) {
        match c {
            Some(c) => {
                self.write_u8(1);
                self.write_u32(u32::from_le_bytes([c.red, c.green, c.blue, c.alpha]));
            }
            None => self.write_u8(0),
        }
    }

    #[inline]
    fn write_opt_decoration(&mut self, d: Option<TextDecoration>) {
        match d {
            Some(d) => {
                self.write_u8(1);
                self.write_u8(d.style as u8);
                self.write_u32(u32::from_le_bytes([
                    d.color.red,
                    d.color.green,
                    d.color.blue,
                    d.color.alpha,
                ]));
            }
            None => self.write_u8(0),
        }
    }

    #[inline]
    fn write_opt_coords(&mut self, coords: Option<&[f32]>) {
        match coords {
            Some(slice) => {
                self.write_u8(1);
                self.write_usize(slice.len());
                for &v in slice {
                    self.write_u32(canon_f32(v));
                }
            }
            None => self.write_u8(0),
        }
    }

    #[inline]
    fn write_opt_bool(&mut self, b: Option<bool>) {
        self.write_u8(match b {
            None => 0,
            Some(false) => 1,
            Some(true) => 2,
        });
    }

    #[inline]
    fn write_opt_u8(&mut self, v: Option<u8>) {
        match v {
            Some(v) => {
                self.write_u8(1);
                self.write_u8(v);
            }
            None => self.write_u8(0),
        }
    }

    #[inline]
    fn finish(self) -> [u64; 2] {
        let mut b = self.b;
        b ^= b >> 30;
        b = b.wrapping_mul(0xbf58_476d_1ce4_e5b9);
        b ^= b >> 27;
        b = b.wrapping_mul(0x94d0_49bb_1331_11eb);
        b ^= b >> 31;
        [self.a.finish(), b]
    }
}

#[inline]
fn canon_f64(v: f64) -> u64 {
    if v == 0.0 { 0 } else { v.to_bits() }
}

#[inline]
fn canon_f32(v: f32) -> u32 {
    if v == 0.0 { 0 } else { v.to_bits() }
}

/// Computes a 128-bit fingerprint covering every `PropertyId`, `Flag`, `Action`, and `Role`
/// exposed by AccessKit 0.25 without allocating. Update this list when bumping `accesskit` if
/// new node properties, flags, or actions are added.
pub(super) fn hash_node(node: &AkNode) -> [u64; 2] {
    let mut h = DualHasher::new();
    h.write_u8(node.role() as u8);

    let mut actions = 0u32;
    let mut child_actions = 0u32;
    for (bit, &action) in ALL_ACTIONS.iter().enumerate() {
        if node.supports_action(action) {
            actions |= 1u32 << bit;
        }
        if node.child_supports_action(action) {
            child_actions |= 1u32 << bit;
        }
    }
    h.write_u32(actions);
    h.write_u32(child_actions);

    let flag_bits = [
        node.is_hidden(),
        node.is_multiselectable(),
        node.is_required(),
        node.is_visited(),
        node.is_busy(),
        node.is_live_atomic(),
        node.is_modal(),
        node.is_touch_transparent(),
        node.is_read_only(),
        node.is_disabled(),
        node.is_italic(),
        node.clips_children(),
        node.is_line_breaking_object(),
        node.is_page_breaking_object(),
        node.is_spelling_error(),
        node.is_grammar_error(),
        node.is_search_match(),
        node.is_suggestion(),
    ];
    let mut flags = 0u32;
    for (bit, on) in flag_bits.into_iter().enumerate() {
        if on {
            flags |= 1u32 << bit;
        }
    }
    h.write_u32(flags);

    // NodeIdVec properties
    h.write_ids(node.children());
    h.write_ids(node.controls());
    h.write_ids(node.details());
    h.write_ids(node.described_by());
    h.write_ids(node.flow_to());
    h.write_ids(node.labelled_by());
    h.write_ids(node.owns());
    h.write_ids(node.radio_group());

    // NodeId properties
    h.write_opt_id(node.active_descendant());
    h.write_opt_id(node.error_message());
    h.write_opt_id(node.in_page_link_target());
    h.write_opt_id(node.member_of());
    h.write_opt_id(node.next_on_line());
    h.write_opt_id(node.previous_on_line());
    h.write_opt_id(node.popup_for());

    // String properties
    h.write_opt_str(node.label());
    h.write_opt_str(node.description());
    h.write_opt_str(node.value());
    h.write_opt_str(node.access_key());
    h.write_opt_str(node.author_id());
    h.write_opt_str(node.class_name());
    h.write_opt_str(node.font_family());
    h.write_opt_str(node.html_id());
    h.write_opt_str(node.html_tag());
    h.write_opt_str(node.inner_html());
    h.write_opt_str(node.keyboard_shortcut());
    h.write_opt_str(node.language());
    h.write_opt_str(node.placeholder());
    h.write_opt_str(node.role_description());
    h.write_opt_str(node.state_description());
    h.write_opt_str(node.tooltip());
    h.write_opt_str(node.url());
    h.write_opt_str(node.row_index_text());
    h.write_opt_str(node.column_index_text());
    h.write_opt_str(node.braille_label());
    h.write_opt_str(node.braille_role_description());

    // f64 properties
    h.write_opt_f64(node.scroll_x());
    h.write_opt_f64(node.scroll_x_min());
    h.write_opt_f64(node.scroll_x_max());
    h.write_opt_f64(node.scroll_y());
    h.write_opt_f64(node.scroll_y_min());
    h.write_opt_f64(node.scroll_y_max());
    h.write_opt_f64(node.numeric_value());
    h.write_opt_f64(node.min_numeric_value());
    h.write_opt_f64(node.max_numeric_value());
    h.write_opt_f64(node.numeric_value_step());
    h.write_opt_f64(node.numeric_value_jump());

    // f32 properties
    h.write_opt_f32(node.font_size());
    h.write_opt_f32(node.font_weight());

    // usize properties
    h.write_opt_usize(node.row_count());
    h.write_opt_usize(node.column_count());
    h.write_opt_usize(node.row_index());
    h.write_opt_usize(node.column_index());
    h.write_opt_usize(node.row_span());
    h.write_opt_usize(node.column_span());
    h.write_opt_usize(node.level());
    h.write_opt_usize(node.size_of_set());
    h.write_opt_usize(node.position_in_set());

    // Color properties
    h.write_opt_color(node.color_value());
    h.write_opt_color(node.background_color());
    h.write_opt_color(node.foreground_color());

    // TextDecoration properties
    h.write_opt_decoration(node.overline());
    h.write_opt_decoration(node.strikethrough());
    h.write_opt_decoration(node.underline());

    // LengthVec properties
    h.write_bytes(node.character_lengths());
    h.write_bytes(node.word_starts());

    // CoordVec properties
    h.write_opt_coords(node.character_positions());
    h.write_opt_coords(node.character_widths());

    // bool properties
    h.write_opt_bool(node.is_expanded());
    h.write_opt_bool(node.is_selected());

    // Unique enum properties
    h.write_opt_u8(node.invalid().map(|v| v as u8));
    h.write_opt_u8(node.toggled().map(|v| v as u8));
    h.write_opt_u8(node.live().map(|v| v as u8));
    h.write_opt_u8(node.text_direction().map(|v| v as u8));
    h.write_opt_u8(node.orientation().map(|v| v as u8));
    h.write_opt_u8(node.sort_direction().map(|v| v as u8));
    h.write_opt_u8(node.aria_current().map(|v| v as u8));
    h.write_opt_u8(node.auto_complete().map(|v| v as u8));
    h.write_opt_u8(node.has_popup().map(|v| v as u8));
    h.write_opt_u8(node.list_style().map(|v| v as u8));
    h.write_opt_u8(node.text_align().map(|v| v as u8));
    h.write_opt_u8(node.vertical_offset().map(|v| v as u8));

    // Transform, bounds, text_selection, tree_id
    match node.transform() {
        Some(aff) => {
            h.write_u8(1);
            for c in aff.as_coeffs() {
                h.write_u64(canon_f64(c));
            }
        }
        None => h.write_u8(0),
    }
    match node.bounds() {
        Some(r) => {
            h.write_u8(1);
            for c in [r.x0, r.y0, r.x1, r.y1] {
                h.write_u64(canon_f64(c));
            }
        }
        None => h.write_u8(0),
    }
    match node.text_selection() {
        Some(sel) => {
            h.write_u8(1);
            h.write_u64(sel.anchor.node.0);
            h.write_usize(sel.anchor.character_index);
            h.write_u64(sel.focus.node.0);
            h.write_usize(sel.focus.character_index);
        }
        None => h.write_u8(0),
    }
    match node.tree_id() {
        Some(tid) => {
            h.write_u8(1);
            h.write_bytes(tid.0.as_bytes());
        }
        None => h.write_u8(0),
    }

    // CustomActions
    let custom = node.custom_actions();
    h.write_usize(custom.len());
    for action in custom {
        h.write_u32(action.id as u32);
        h.write_bytes(action.description.as_bytes());
    }

    h.finish()
}

#[cfg(test)]
#[path = "sent_tests.rs"]
mod tests;
