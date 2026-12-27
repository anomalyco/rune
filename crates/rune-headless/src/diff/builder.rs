//! WAI-ARIA helpers and type-erased virtualized [`HeadlessDiff`] builder for [`crate::diff`].

use std::borrow::Cow;
use std::rc::Rc;

use rune::{Direction, El, GrowthSpec, KeyHandler, ScrollSpec, StateAccess, StateRef, Tx, col, el};

use crate::{Lens, nonblank, pin_lens};

use super::LineKind;
use super::rows::{DiffKeyAction, DiffVisibleRow};
use super::state::DiffState;

// ---- ARIA helpers & type-erased virtualized builder ----

/// Decorates `el` as a focusable WAI-ARIA `region` hosting a diff view with optional
/// `aria-activedescendant`.
pub fn aria_diff_region(el: El, label: Option<&str>, active_descendant: Option<&str>) -> El {
    let mut e = el.role("region").focusable(true);
    if let Some(lbl) = label.and_then(nonblank) {
        e = e.label(lbl);
    }
    if let Some(id) = active_descendant.filter(|s| !s.is_empty()) {
        e = e.active_descendant(id);
    }
    e
}

/// Decorates `el` as a file collapse toggle header (`role="button"`, `aria-expanded`).
pub fn aria_diff_file(el: El, path: &str, collapsed: bool) -> El {
    el.role("button")
        .label(format!("Diff file {path}"))
        .focusable(true)
        .expanded(!collapsed)
}

/// Decorates `el` as a diff line `listitem` with descriptive kind/line-number label, selection,
/// and 1-based set position.
pub fn aria_diff_line(
    el: El,
    kind: LineKind,
    old_num: Option<u32>,
    new_num: Option<u32>,
    selected: bool,
    pos_in_set: usize,
    set_size: usize,
) -> El {
    let tag = match kind {
        LineKind::Added => "Added",
        LineKind::Removed => "Removed",
        LineKind::Context => "Context",
    };
    let loc = match (old_num, new_num) {
        (Some(o), Some(n)) => format!("old {o}, new {n}"),
        (Some(o), None) => format!("old {o}"),
        (None, Some(n)) => format!("new {n}"),
        (None, None) => "line".into(),
    };
    el.role("listitem")
        .label(format!("{tag}, {loc}"))
        .focus_selected(selected)
        .position_in_set(pos_in_set, set_size)
}

/// Type-erased read-only projection from [`StateRef`] to `&DiffState`.
pub type DiffStateRef = Rc<dyn for<'a> Fn(StateRef<'a>) -> &'a DiffState>;
/// Type-erased virtualized diff row renderer `(state_ref, visible_index, row) -> El`.
pub type DiffRowRender = Rc<dyn Fn(StateRef<'_>, usize, &DiffVisibleRow) -> El>;
/// Type-erased callback notified for every non-ignored [`DiffKeyAction`].
pub type DiffActionHandler = Rc<dyn Fn(StateAccess<'_>, DiffKeyAction, &mut Tx)>;

/// Zero-chrome, type-erased virtualized diff builder over [`DiffState`] and
/// [`rune::El::virtual_rows_erased`].
pub struct HeadlessDiff {
    key: String,
    label: Option<String>,
    estimated_row_height: f32,
    page_step: usize,
    version: u64,
    container: Option<El>,
    state_ref: Option<DiffStateRef>,
    state_mut: Option<Lens<DiffState>>,
    render_row: Option<DiffRowRender>,
    on_action: Option<DiffActionHandler>,
}

impl HeadlessDiff {
    /// Creates a headless virtualized diff builder keyed `key`.
    #[inline]
    pub fn new(key: impl Into<String>) -> Self {
        Self::new_inner(key.into())
    }

    fn new_inner(key: String) -> Self {
        Self {
            key,
            label: None,
            estimated_row_height: 20.0,
            page_step: 20,
            version: 0,
            container: None,
            state_ref: None,
            state_mut: None,
            render_row: None,
            on_action: None,
        }
    }

    /// Sets the accessible label on the diff `region`.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Sets the estimated row height in points for virtualization.
    pub fn estimated_row_height(mut self, height: f32) -> Self {
        self.estimated_row_height = if height.is_finite() {
            height.max(1.0)
        } else {
            20.0
        };
        self
    }

    /// Sets the `PageUp` / `PageDown` step in navigable lines (`20` by default).
    pub fn page_step(mut self, lines: usize) -> Self {
        self.page_step = lines.max(1);
        self
    }

    /// Sets the row-content version forwarded to [`El::virtual_rows_version`].
    pub fn version(mut self, version: u64) -> Self {
        self.version = version;
        self
    }

    /// Supplies a custom root container element (sized/styled by the caller).
    pub fn container(mut self, container: El) -> Self {
        self.container = Some(container);
        self
    }

    /// Binds typed read/write projections to the app-owned [`DiffState`].
    pub fn state<S: 'static>(
        self,
        get: impl Fn(&S) -> &DiffState + 'static,
        get_mut: impl Fn(&mut S) -> &mut DiffState + 'static,
    ) -> Self {
        let r: DiffStateRef = Rc::new(move |s: StateRef<'_>| get(s.downcast::<S>()));
        let w: Lens<DiffState> = Rc::new(pin_lens(move |s: StateAccess<'_>| {
            get_mut(s.downcast::<S>())
        }));
        self.state_lens(r, w)
    }

    /// Type-erased counterpart to [`Self::state`].
    pub fn state_lens(mut self, get: DiffStateRef, get_mut: Lens<DiffState>) -> Self {
        self.state_ref = Some(get);
        self.state_mut = Some(get_mut);
        self
    }

    /// Supplies a typed row renderer `(&S, visible_index, &DiffVisibleRow) -> El`.
    pub fn render_row<S: 'static>(
        self,
        f: impl Fn(&S, usize, &DiffVisibleRow) -> El + 'static,
    ) -> Self {
        self.render_row_erased(Rc::new(move |s, i, r| f(s.downcast::<S>(), i, r)))
    }

    /// Type-erased counterpart to [`Self::render_row`].
    pub fn render_row_erased(mut self, render: DiffRowRender) -> Self {
        self.render_row = Some(render);
        self
    }

    /// Registers a callback receiving every non-ignored [`DiffKeyAction`].
    pub fn on_action<S: 'static>(
        self,
        f: impl Fn(&mut S, DiffKeyAction, &mut Tx) + 'static,
    ) -> Self {
        self.on_action_handler(Rc::new(move |s, a, tx| f(s.downcast::<S>(), a, tx)))
    }

    /// Type-erased counterpart to [`Self::on_action`].
    pub fn on_action_handler(mut self, handler: DiffActionHandler) -> Self {
        self.on_action = Some(handler);
        self
    }

    /// Builds the accessible, zero-chrome virtualized diff `region`.
    pub fn build(self, snapshot: &DiffState) -> El {
        let count = snapshot.visible_rows().len();
        let active_key = snapshot
            .cursor_row_index()
            .and_then(|ri| snapshot.visible_rows().get(ri))
            .map(|r| r.element_key(&self.key));

        let mut root = self.container.unwrap_or_else(col);
        if root.key_ref().is_none() && !self.key.is_empty() {
            root = root.key(self.key.clone());
        }
        root = aria_diff_region(root, self.label.as_deref(), active_key.as_deref());

        if let Some(state_mut) = self.state_mut {
            let page = self.page_step;
            let on_action = self.on_action;
            root = root.on_key_handler(KeyHandler::from_erased(move |mut s, ev, tx| {
                let has_text_sel = |tx: &Tx| tx.virtual_document_selection().is_some() || tx.text_selection().is_some();
                if matches!(ev.key, rune::Key::Command('c')) && has_text_sel(tx) {
                    return false;
                }
                let rtl = tx.key_direction() == Direction::Rtl;
                let action = state_mut(s.reborrow()).handle_key_with_rtl(ev, page, rtl);
                if action == DiffKeyAction::Ignored {
                    return false;
                }
                if matches!(action, DiffKeyAction::SelectionChanged(Some(_))) && has_text_sel(tx) {
                    tx.clear_text_selection();
                }
                if let Some(cb) = &on_action {
                    cb(s, action, tx);
                }
                true
            }));
        }

        if let Some(state_ref) = self.state_ref {
            let get_k = state_ref.clone();
            let prefix_k = self.key.clone();
            let prefix_b = self.key.clone();
            let render_row = self.render_row;
            let list = col()
                .key([self.key.as_str(), "-rows"].concat())
                .role("list")
                .w_full()
                .growth(GrowthSpec::default())
                .virtual_rows_erased(
                    count,
                    self.estimated_row_height,
                    move |s, i| {
                        let st = get_k(s);
                        match st.visible_rows().get(i) {
                            Some(row) => Cow::Owned(row.element_key(&prefix_k)),
                            None => Cow::Owned(format!("{prefix_k}-r{i}")),
                        }
                    },
                    move |s, i| {
                        let st = state_ref(s);
                        let Some(row) = st.visible_rows().get(i) else {
                            return el();
                        };
                        let mut node = match &render_row {
                            Some(r) => r(s, i, row),
                            None => el(),
                        };
                        if node.key_ref().is_none() {
                            node = node.key(row.element_key(&prefix_b));
                        }
                        node
                    },
                )
                .virtual_rows_version(self.version);
            root.scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(list)
        } else {
            root
        }
    }
}
