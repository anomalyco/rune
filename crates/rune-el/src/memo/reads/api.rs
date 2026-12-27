//! Records of `Cx` reads for the memo building, and the layout reads a component makes inside a
//! view without a `Cx`.

use super::*;
use crate::runtime::layout_read::{encode_user_key, scoped_key, size, window_key};

/// Records a `Cx::window_size` read for the memo building, if any.
#[doc(hidden)] pub fn read_window_size(size: (f32, f32)) {
    record(|| Read::WindowSize(size));
}

/// Records a `Cx::window_width` read for the memo building, if any.
#[doc(hidden)] pub fn read_window_width(width: f32) {
    record(|| Read::WindowWidth(width));
}

/// Records a `Cx::window_height` read for the memo building, if any.
#[doc(hidden)] pub fn read_window_height(height: f32) {
    record(|| Read::WindowHeight(height));
}

/// Records a `Cx::visible_viewport` read for the memo building, if any.
#[doc(hidden)] pub fn read_visible_viewport(rect: [f32; 4]) {
    record(|| Read::VisibleViewport(rect));
}

/// Records a `Cx::keyboard_inset` or `Cx::keyboard_inset_target` read for the memo building, if any.
#[doc(hidden)] pub fn read_keyboard_inset() {
    record(|| Read::KeyboardInset);
}

/// Records a `Cx::keyboard_shift` policy call on the active memo scope and innermost recording
/// frame (if any) so reused memos replay it in last-call-wins order.
#[doc(hidden)] pub fn record_keyboard_shift(policy: crate::KeyboardShift) {
    SCOPES.with_borrow_mut(|scopes| {
        let Some(s) = scopes.last_mut().filter(|s| !s.verifying) else { return };
        s.replayed.keyboard_shift = Some(policy);
        if !s.reads.is_empty() {
            note_reads(&mut s.reads, &[Read::KeyboardShift(policy)], &[], &[], &[]);
        }
    });
}

/// Records a `Cx::unoccluded_viewport_size` read for the memo building, if any.
#[doc(hidden)] pub fn read_unoccluded_viewport_size(size: (f32, f32)) {
    record(|| Read::UnoccludedViewportSize(size));
}

/// Records a `Cx::keyboard_resizes_viewport` read for the memo building, if any.
#[doc(hidden)] pub fn read_keyboard_resizes_viewport(resizes: bool) {
    record(|| Read::KeyboardResizesViewport(resizes));
}

/// Records a `Cx::window_focused` read for the memo building, if any.
#[doc(hidden)] pub fn read_window_focused(focused: bool) {
    record(|| Read::WindowFocused(focused));
}

/// Records a `Cx::a11y_active` read for the memo building, if any.
#[doc(hidden)] pub fn read_a11y_active(active: bool) {
    record(|| Read::A11yActive(active));
}

/// Records a `Cx::system_screen_reader` read for the memo building, if any.
#[doc(hidden)] pub fn read_system_screen_reader(cell: &Rc<Cell<bool>>, active: bool) {
    record(|| Read::SystemScreenReader(Rc::clone(cell), active));
}

/// Records a `Cx::popup_menu_fallback_open` or `PopupMenuRequest::is_open` read for the memo
/// building, if any.
#[doc(hidden)] pub fn read_popup_open(flag: &Rc<Cell<bool>>, open: bool) {
    record(|| Read::PopupOpen(Rc::clone(flag), open));
}

/// Records a `Cx::edr_headroom` read for the memo building, if any.
#[doc(hidden)] pub fn read_edr_headroom(cell: &Rc<Cell<crate::EdrHeadroom>>, value: crate::EdrHeadroom) {
    record(|| Read::EdrHeadroom(Rc::clone(cell), value));
}

/// Records a `Cx::shader_status` / `Cx::is_shader_ready` read for the memo building, if any.
#[doc(hidden)] pub fn read_shader_status(
    cell: &crate::runtime::ShaderStatusCell,
    hash: u64,
    status: crate::ShaderStatus,
) {
    record(|| Read::ShaderStatus(cell.clone(), hash, status));
}

/// Records a `Cx::network_status` read for the memo building, if any.
#[doc(hidden)] pub fn read_network_status(cell: &Rc<Cell<crate::NetworkStatus>>, value: crate::NetworkStatus) {
    record(|| Read::NetworkStatus(Rc::clone(cell), value));
}

/// Records a `Cx::input_source` read for the memo building, if any.
#[doc(hidden)] pub fn read_input_source(cell: &Rc<Cell<u64>>, generation: u64) {
    record(|| Read::InputSource(Rc::clone(cell), generation));
}

/// Records a `Cx::clock_generation` read for the memo building, if any.
#[doc(hidden)] pub fn read_clock_generation(cell: &Rc<Cell<u64>>, generation: u64) {
    record(|| Read::ClockGeneration(Rc::clone(cell), generation));
}

/// Records an external generation-cell read for the memo building, if any.
#[doc(hidden)] pub fn read_external_generation(cell: &Rc<Cell<u64>>, generation: u64) {
    record(|| Read::ExternalGeneration(Rc::clone(cell), generation));
}

/// Records a `Cx::wake_at_wall_time` / `Cx::wake_at_unix` request for the memo building, if any.
#[doc(hidden)] pub fn read_wall_wake(cell: &Rc<Cell<i128>>, deadline_ns: i128) {
    record(|| Read::WallWake(Rc::clone(cell), deadline_ns));
}

/// Records a `Cx::system_chrome` read for the memo building, if any.
#[doc(hidden)] pub fn read_system_chrome(
    cell: &Rc<Cell<crate::SystemChrome>>,
    value: crate::SystemChrome,
) {
    record(|| Read::SystemChrome(Rc::clone(cell), value));
}

/// Records a `Cx::shortcuts_inhibit_status` read for the memo building, if any.
#[doc(hidden)] pub fn read_shortcuts_inhibit_status(
    cell: &Rc<Cell<crate::ShortcutsInhibitStatus>>,
    value: crate::ShortcutsInhibitStatus,
) {
    record(|| Read::ShortcutsInhibitStatus(Rc::clone(cell), value));
}

/// Records a `Cx::blur_allowed` read for the memo building, if any.
#[doc(hidden)] pub fn read_blur_allowed(cell: &Rc<Cell<bool>>, value: bool) {
    record(|| Read::BlurAllowed(Rc::clone(cell), value));
}

/// Records a `Cx::current_url` read for the memo building, if any.
#[doc(hidden)] pub fn read_current_url(cell: &Rc<Cell<u64>>, generation: u64) {
    record(|| Read::CurrentUrl(Rc::clone(cell), generation));
}

/// Records a `Cx::caret` read for the memo building, if any.
#[doc(hidden)] pub fn read_caret(key: &str, rect: Option<[f32; 4]>) {
    record(|| Read::Caret(Rc::from(key), rect));
}

/// Records a `Cx::layout` read for the memo building, if any.
#[doc(hidden)] pub fn read_layout(key: &str, rect: Option<[f32; 4]>) {
    record(|| Read::Layout(Rc::from(key), rect));
}

/// Records a `Cx::selection_rects` read for the memo building, if any.
#[doc(hidden)] pub fn read_selection(boxes: &Rc<[[f32; 4]]>) {
    record(|| Read::Selection(boxes.clone()));
}

/// Records a `Cx::field_selection_rects` read for the memo building, if any.
#[doc(hidden)] pub fn read_field_selection(key: &str, boxes: &Rc<[[f32; 4]]>) {
    record(|| Read::FieldSelection(Rc::from(key), boxes.clone()));
}

/// Records a `Cx::touch_selection_snapshot` read for the memo building, if any.
#[doc(hidden)] pub fn read_touch_selection(snapshot: Option<crate::TouchSelectionSnapshot>) {
    record(|| Read::TouchSelection(snapshot));
}

/// Records a `Cx::layout_with` read for the memo building, if any.
#[doc(hidden)] pub fn read_layout_with(key: &str, same: &Same, rect: Option<[f32; 4]>) {
    record(|| Read::LayoutWith(Rc::from(key), same.clone(), rect));
}

/// Records a `Cx::anchor_placement` read for the memo building, if any.
#[doc(hidden)] pub fn read_anchor_placement(key: &str, placement: Option<(crate::Side, crate::Align)>) {
    record(|| Read::AnchorPlacement(Rc::from(key), placement));
}

/// [`Cx::layout`](crate::Cx::layout) for a component that builds inside a view without taking
/// [`Cx`](crate::Cx); `None` outside a view build.
pub fn layout(key: &str) -> Option<[f32; 4]> {
    let key = encode_user_key(key);
    let key = key.as_ref();
    read_outside_cx(key, |rect| Read::Layout(Rc::from(key), rect)).flatten()
}

/// [`Cx::layout_with`](crate::Cx::layout_with) for a component that builds inside a view
/// without taking [`Cx`](crate::Cx); `None` outside a view build.
pub fn layout_with<T: PartialEq + 'static>(key: &str, f: impl Fn([f32; 4]) -> T + 'static) -> Option<T> {
    let key = encode_user_key(key);
    let key = key.as_ref();
    let mut value = None;
    let found = read_outside_cx(key, |rect| {
        value = rect.map(&f);
        let same = Same::new(f);
        Read::LayoutWith(Rc::from(key), same, rect)
    });
    found.and(value)
}

/// [`Cx::layout_size`](crate::Cx::layout_size) for a component that builds inside a view
/// without taking [`Cx`](crate::Cx); `None` outside a view build.
pub fn layout_size(key: &str) -> Option<[f32; 2]> {
    layout_with(key, size)
}

/// [`Cx::window_layout`](crate::Cx::window_layout) for a component that builds inside a view
/// without taking [`Cx`](crate::Cx); `None` outside a view build.
pub fn window_layout(key: &str) -> Option<[f32; 4]> {
    layout(&window_key(key))
}

/// [`Cx::window_layout_with`](crate::Cx::window_layout_with) for a component that builds
/// inside a view without taking [`Cx`](crate::Cx); `None` outside a view build.
pub fn window_layout_with<T: PartialEq + 'static>(key: &str, f: impl Fn([f32; 4]) -> T + 'static) -> Option<T> {
    layout_with(&window_key(key), f)
}

/// [`Cx::layout_in`](crate::Cx::layout_in) for a component that builds inside a view without
/// taking [`Cx`](crate::Cx); `None` outside a view build.
pub fn layout_in(scope: &str, key: &str) -> Option<[f32; 4]> {
    layout(&scoped_key(scope, key))
}

/// [`Cx::layout_in_with`](crate::Cx::layout_in_with) for a component that builds inside a view
/// without taking [`Cx`](crate::Cx); `None` outside a view build.
pub fn layout_in_with<T: PartialEq + 'static>(scope: &str, key: &str, f: impl Fn([f32; 4]) -> T + 'static) -> Option<T> {
    layout_with(&scoped_key(scope, key), f)
}

/// [`Cx::layout_size_in`](crate::Cx::layout_size_in) for a component that builds inside a view
/// without taking [`Cx`](crate::Cx); `None` outside a view build.
pub fn layout_size_in(scope: &str, key: &str) -> Option<[f32; 2]> {
    layout_with(&scoped_key(scope, key), size)
}

/// [`Cx::window_layout_in`](crate::Cx::window_layout_in) for a component that builds inside a
/// view without taking [`Cx`](crate::Cx); `None` outside a view build.
pub fn window_layout_in(scope: &str, key: &str) -> Option<[f32; 4]> {
    layout(&window_key(&scoped_key(scope, key)))
}

/// [`Cx::window_layout_in_with`](crate::Cx::window_layout_in_with) for a component that builds
/// inside a view without taking [`Cx`](crate::Cx); `None` outside a view build.
pub fn window_layout_in_with<T: PartialEq + 'static>(scope: &str, key: &str, f: impl Fn([f32; 4]) -> T + 'static) -> Option<T> {
    layout_with(&window_key(&scoped_key(scope, key)), f)
}

/// [`Cx::anchor_placement`](crate::Cx::anchor_placement) for a component that builds inside a
/// view without taking [`Cx`](crate::Cx); `None` outside a view build.
///
/// ```no_run
/// use rune::{Side, memo};
/// let side = memo::anchor_placement("parent-menu").map_or(Side::Right, |(s, _)| s);
/// ```
pub fn anchor_placement(key: &str) -> Option<(crate::Side, crate::Align)> {
    SCOPES.with_borrow_mut(|scopes| {
        let s = scopes.last_mut()?;
        let placement = seen_placement(&s.seen.layout, key);
        if s.verifying { return placement; }
        note_read(&mut s.replayed.layout, &anchor_key(key), None);
        if !s.reads.is_empty() {
            note_reads(&mut s.reads, &[Read::AnchorPlacement(Rc::from(key), placement)], &[], &[], &[]);
        }
        placement
    })
}

/// [`Cx::window_size`](crate::Cx::window_size) for a component that builds inside a view without
/// taking [`Cx`](crate::Cx); `None` outside a view build.
pub fn window_size() -> Option<(f32, f32)> {
    SCOPES.with_borrow_mut(|scopes| {
        let s = scopes.last_mut()?;
        let size = s.seen.window_size;
        if s.verifying { return Some(size); }
        s.replayed.window_size = crate::runtime::WindowSizeRead::BOTH;
        if !s.reads.is_empty() {
            note_reads(&mut s.reads, &[Read::WindowSize(size)], &[], &[], &[]);
        }
        Some(size)
    })
}

/// [`Cx::window_width`](crate::Cx::window_width) for a component that builds inside a view
/// without taking [`Cx`](crate::Cx); `None` outside a view build.
pub fn window_width() -> Option<f32> {
    SCOPES.with_borrow_mut(|scopes| {
        let s = scopes.last_mut()?;
        let width = s.seen.window_size.0;
        if s.verifying { return Some(width); }
        s.replayed.window_size.width = true;
        if !s.reads.is_empty() {
            note_reads(&mut s.reads, &[Read::WindowWidth(width)], &[], &[], &[]);
        }
        Some(width)
    })
}

/// [`Cx::window_height`](crate::Cx::window_height) for a component that builds inside a view
/// without taking [`Cx`](crate::Cx); `None` outside a view build.
pub fn window_height() -> Option<f32> {
    SCOPES.with_borrow_mut(|scopes| {
        let s = scopes.last_mut()?;
        let height = s.seen.window_size.1;
        if s.verifying { return Some(height); }
        s.replayed.window_size.height = true;
        if !s.reads.is_empty() {
            note_reads(&mut s.reads, &[Read::WindowHeight(height)], &[], &[], &[]);
        }
        Some(height)
    })
}

/// A layout read of `key` made without a `Cx`, counted toward the view and the memo building,
/// if any: `read` turns the rect the view sees into its record. The rect, or `None` outside a
/// view build.
fn read_outside_cx(key: &str, read: impl FnOnce(Option<[f32; 4]>) -> Read) -> Option<Option<[f32; 4]>> {
    SCOPES.with_borrow_mut(|scopes| {
        let s = scopes.last_mut()?;
        let rect = seen_rect(&s.seen.layout, key);
        let made = read(rect);
        if s.verifying { return Some(rect); }
        let same = match &made { Read::LayoutWith(_, same, _) => Some(same.clone()), _ => None };
        note_read(&mut s.replayed.layout, key, same);
        if !s.reads.is_empty() {
            note_reads(&mut s.reads, &[made], &[], &[], &[]);
        }
        Some(rect)
    })
}

fn record(read: impl FnOnce() -> Read) {
    SCOPES.with_borrow_mut(|scopes| {
        if let Some(s) = scopes.last_mut().filter(|s| !s.verifying)
            && !s.reads.is_empty()
        {
            note_reads(&mut s.reads, &[read()], &[], &[], &[]);
        }
    });
}
