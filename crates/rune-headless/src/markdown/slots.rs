//! Pluggable type-erased slots, WAI-ARIA helpers, and zero-chrome [`MarkdownSlots`] builder
//! for [`crate::markdown`].

use std::ops::Range;
use std::rc::Rc;

use rune::{
    El, Key, KeyHandler, LinkHandler, LinkSecondaryHandler, PointerPress, StateAccess, Tx,
    TxHandler, col, el, row, text,
};

use crate::nonblank;

use super::{
    MarkdownBlock, MarkdownDocument, MarkdownHighlight, MarkdownHighlightState, MarkdownInline,
    MarkdownListItem, MarkdownTaskState,
};

/// Maximum recursive block nesting depth rendered by [`MarkdownSlots`] (depths `0..128`).
///
/// Blocks at or beyond this depth render as empty containers.
pub(super) const MAX_MARKDOWN_DEPTH: usize = 128;

enum FrameKind<'a> {
    Document { blocks: &'a [MarkdownBlock] },
    BlockQuote { blocks: &'a [MarkdownBlock], key: String, depth: usize },
    List { items: &'a [MarkdownListItem], key: String, depth: usize },
    ListItem { li: El, blocks: &'a [MarkdownBlock], key: String, depth: usize },
}

struct Frame<'a> {
    kind: FrameKind<'a>,
    next: usize,
    children: Vec<El>,
}

// ---- Pluggable type-erased slots & builder ----

/// Context passed to [`MarkdownSlots::code_slot`].
#[derive(Clone, Debug)]
pub struct CodeBlockCtx<'a> {
    pub language: Option<&'a str>,
    pub code: &'a str,
    pub source: Range<usize>,
    pub highlights: &'a [MarkdownHighlight],
}

/// Context passed to [`MarkdownSlots::diagram_slot`].
#[derive(Clone, Debug)]
pub struct DiagramBlockCtx<'a> {
    pub kind: &'a str,
    pub code: &'a str,
    pub source: Range<usize>,
}

/// Context passed to [`MarkdownSlots::math_slot`].
#[derive(Clone, Debug)]
pub struct MathBlockCtx<'a> {
    pub tex: &'a str,
    pub source: Range<usize>,
}

/// Context passed to [`MarkdownSlots::image_slot`].
#[derive(Clone, Debug)]
pub struct InlineImageCtx<'a> {
    pub url: &'a str,
    pub alt: &'a str,
    pub title: Option<&'a str>,
    pub source: Range<usize>,
}

/// Type-erased callback invoked when an interactive GFM task checkbox is toggled:
/// `(state, marker_byte_offset, next_state, tx)`.
pub type TaskToggleHandler = Rc<dyn Fn(StateAccess<'_>, usize, MarkdownTaskState, &mut Tx)>;
/// Pluggable slot for rendering code blocks.
pub type CodeBlockSlot = Rc<dyn Fn(&CodeBlockCtx<'_>) -> El>;
/// Pluggable slot for rendering diagram blocks (e.g. Mermaid).
pub type DiagramSlot = Rc<dyn Fn(&DiagramBlockCtx<'_>) -> El>;
/// Pluggable slot for rendering display math blocks.
pub type MathSlot = Rc<dyn Fn(&MathBlockCtx<'_>) -> El>;
/// Pluggable slot for rendering inline images.
pub type InlineImageSlot = Rc<dyn Fn(&InlineImageCtx<'_>) -> El>;
/// Pluggable slot for rendering a paragraph's inline content with intersecting highlights.
pub type ParagraphSlot = Rc<dyn Fn(&[MarkdownInline], &[MarkdownHighlight]) -> El>;
/// Pluggable slot for rendering a heading (`level`, `inlines`, `id`, `highlights`).
pub type HeadingSlot = Rc<dyn Fn(u8, &[MarkdownInline], Option<&str>, &[MarkdownHighlight]) -> El>;
/// Pluggable slot for rendering a GFM task indicator given its current state and interactivity.
pub type TaskBoxSlot = Rc<dyn Fn(MarkdownTaskState, bool) -> El>;

/// Decorates `el` as a WAI-ARIA `document` container for rendered Markdown.
pub fn aria_markdown_document(el: El, label: Option<&str>) -> El {
    let mut e = el.role("document");
    if let Some(lbl) = label.and_then(nonblank) {
        e = e.label(lbl);
    }
    e
}

/// Decorates `el` as a WAI-ARIA `heading` with `aria-level` clamped to `1..=6`.
pub fn aria_markdown_heading(el: El, level: u8) -> El {
    el.role("heading").level(u32::from(level.clamp(1, 6)))
}

/// Decorates `el` as a WAI-ARIA `checkbox` representing a GFM task (`Open` = unchecked, `Active` =
/// mixed/indeterminate, `Done` = checked). Read-only tasks are marked `aria-disabled` and
/// non-focusable; interactive tasks are focusable.
#[inline]
pub fn aria_markdown_task(
    el: El,
    state: MarkdownTaskState,
    label: impl Into<String>,
    interactive: bool,
) -> El {
    aria_markdown_task_owned(el, state, label.into(), interactive)
}

fn aria_markdown_task_owned(el: El, state: MarkdownTaskState, label: String, interactive: bool) -> El {
    let mut e = el.role("checkbox").label(label).focusable(interactive);
    e = match state {
        MarkdownTaskState::Open => e.checked(false),
        MarkdownTaskState::Active => e.checked_mixed(),
        MarkdownTaskState::Done => e.checked(true),
    };
    if !interactive {
        e = e.aria_disabled(true);
    }
    e
}

/// Zero-chrome headless Markdown builder with pluggable block/inline slots, source-range highlight
/// key routing, read-only or interactive GFM task toggles, and type-erased primary + secondary
/// link handlers.
#[derive(Clone, Default)]
pub struct MarkdownSlots {
    key: String,
    label: Option<String>,
    highlight_prefix: String,
    highlights: Option<MarkdownHighlightState>,
    three_state_tasks: bool,
    code_slot: Option<CodeBlockSlot>,
    diagram_slot: Option<DiagramSlot>,
    math_slot: Option<MathSlot>,
    image_slot: Option<InlineImageSlot>,
    paragraph_slot: Option<ParagraphSlot>,
    heading_slot: Option<HeadingSlot>,
    task_box_slot: Option<TaskBoxSlot>,
    on_link: Option<LinkHandler>,
    on_link_secondary: Option<LinkSecondaryHandler>,
    on_task_toggle: Option<TaskToggleHandler>,
}

impl MarkdownSlots {
    /// Creates a zero-chrome [`MarkdownSlots`] contract keyed `key`.
    pub fn new(key: impl Into<String>) -> Self {
        let key = key.into();
        let highlight_prefix = key.clone();
        Self { key, highlight_prefix, ..Self::default() }
    }

    /// Sets the accessible label on the `document` root.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Supplies highlight state whose keys are formatted as `"{prefix}-match-{i}"`.
    pub fn highlights(mut self, state: MarkdownHighlightState) -> Self {
        self.highlights = Some(state);
        self
    }

    /// Overrides the highlight key prefix used for `Tx::scroll_center_highlight_in`.
    pub fn highlight_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.highlight_prefix = prefix.into();
        self
    }

    /// When `true`, interactive task clicks cycle `Open -> Active -> Done -> Open` instead of
    /// toggling `Open | Active <-> Done`.
    pub fn three_state_tasks(mut self, enabled: bool) -> Self {
        self.three_state_tasks = enabled;
        self
    }

    /// Sets the pluggable code-block renderer slot.
    pub fn code_slot(mut self, slot: impl Fn(&CodeBlockCtx<'_>) -> El + 'static) -> Self {
        self.code_slot = Some(Rc::new(slot));
        self
    }

    /// Sets the pluggable diagram-block renderer slot.
    pub fn diagram_slot(mut self, slot: impl Fn(&DiagramBlockCtx<'_>) -> El + 'static) -> Self {
        self.diagram_slot = Some(Rc::new(slot));
        self
    }

    /// Sets the pluggable display-math renderer slot.
    pub fn math_slot(mut self, slot: impl Fn(&MathBlockCtx<'_>) -> El + 'static) -> Self {
        self.math_slot = Some(Rc::new(slot));
        self
    }

    /// Sets the pluggable inline-image renderer slot.
    pub fn image_slot(mut self, slot: impl Fn(&InlineImageCtx<'_>) -> El + 'static) -> Self {
        self.image_slot = Some(Rc::new(slot));
        self
    }

    /// Sets the pluggable paragraph inline renderer slot.
    pub fn paragraph_slot(
        mut self,
        slot: impl Fn(&[MarkdownInline], &[MarkdownHighlight]) -> El + 'static,
    ) -> Self {
        self.paragraph_slot = Some(Rc::new(slot));
        self
    }

    /// Sets the pluggable heading renderer slot.
    pub fn heading_slot(
        mut self,
        slot: impl Fn(u8, &[MarkdownInline], Option<&str>, &[MarkdownHighlight]) -> El + 'static,
    ) -> Self {
        self.heading_slot = Some(Rc::new(slot));
        self
    }

    /// Sets the pluggable GFM task checkbox visual slot.
    pub fn task_box_slot(mut self, slot: impl Fn(MarkdownTaskState, bool) -> El + 'static) -> Self {
        self.task_box_slot = Some(Rc::new(slot));
        self
    }

    /// Registers a typed primary link handler `(state, url, tx)`.
    pub fn on_link<S: 'static>(self, f: impl Fn(&mut S, &str, &mut Tx) + 'static) -> Self {
        self.on_link_handler(LinkHandler::new(f))
    }

    /// Registers a type-erased primary [`LinkHandler`].
    pub fn on_link_handler(mut self, handler: LinkHandler) -> Self {
        self.on_link = Some(handler);
        self
    }

    /// Registers a typed secondary (right-click / context menu) link handler.
    pub fn on_link_secondary<S: 'static>(
        self,
        f: impl Fn(&mut S, &str, PointerPress, &mut Tx) + 'static,
    ) -> Self {
        self.on_link_secondary_handler(LinkSecondaryHandler::new(f))
    }

    /// Registers a type-erased secondary [`LinkSecondaryHandler`].
    pub fn on_link_secondary_handler(mut self, handler: LinkSecondaryHandler) -> Self {
        self.on_link_secondary = Some(handler);
        self
    }

    /// Registers a typed GFM task toggle handler (presence makes task checkboxes interactive).
    pub fn on_task_toggle<S: 'static>(
        self,
        f: impl Fn(&mut S, usize, MarkdownTaskState, &mut Tx) + 'static,
    ) -> Self {
        self.on_task_toggle_handler(Rc::new(move |s, offset, next, tx| {
            f(s.downcast::<S>(), offset, next, tx)
        }))
    }

    /// Registers a type-erased [`TaskToggleHandler`] (presence makes task checkboxes interactive).
    pub fn on_task_toggle_handler(mut self, handler: TaskToggleHandler) -> Self {
        self.on_task_toggle = Some(handler);
        self
    }

    /// Returns the configured primary [`LinkHandler`], if any.
    pub fn link_handler(&self) -> Option<&LinkHandler> {
        self.on_link.as_ref()
    }

    /// Returns the configured secondary [`LinkSecondaryHandler`], if any.
    pub fn link_secondary_handler(&self) -> Option<&LinkSecondaryHandler> {
        self.on_link_secondary.as_ref()
    }

    /// Returns `true` when task checkboxes are interactive (`on_task_toggle` is attached).
    pub fn tasks_interactive(&self) -> bool {
        self.on_task_toggle.is_some()
    }

    /// Attaches the configured primary and secondary [`LinkHandler`]s onto `el`.
    pub fn wire_links(&self, mut el: El) -> El {
        if let Some(h) = &self.on_link {
            el = el.on_link_handler(h.clone());
        }
        if let Some(h) = &self.on_link_secondary {
            el = el.on_link_secondary_handler(h.clone());
        }
        el
    }

    /// Renders an inline image using [`Self::image_slot`] or a minimal labelled fallback element.
    pub fn render_image(&self, ctx: &InlineImageCtx<'_>) -> El {
        match &self.image_slot {
            Some(slot) => slot(ctx),
            None => el().role("image").label(ctx.alt.to_owned()),
        }
    }

    /// Assembles a zero-chrome accessible `document` element from `doc`.
    pub fn build(&self, doc: &MarkdownDocument) -> El {
        let mut root = col();
        if !self.key.is_empty() {
            root = root.key(self.key.clone());
        }
        let root = aria_markdown_document(root, self.label.as_deref());
        let mut stack = vec![Frame {
            kind: FrameKind::Document { blocks: &doc.blocks },
            next: 0,
            children: Vec::with_capacity(doc.blocks.len()),
        }];

        while let Some(top) = stack.last_mut() {
            let next = top.next;
            let next_block = match &top.kind {
                FrameKind::Document { blocks } if next < blocks.len() => {
                    let blocks = *blocks;
                    Some((&blocks[next], format!("{}-b-{next}", self.key), 0))
                }
                FrameKind::BlockQuote { blocks, key, depth } if next < blocks.len() => {
                    let blocks = *blocks;
                    Some((&blocks[next], format!("{key}-q-{next}"), *depth + 1))
                }
                FrameKind::ListItem { blocks, key, depth, .. } if next < blocks.len() => {
                    let blocks = *blocks;
                    Some((&blocks[next], format!("{key}-b-{next}"), *depth + 1))
                }
                FrameKind::List { items, key, depth } if next < items.len() => {
                    let items = *items;
                    let item = &items[next];
                    let depth = *depth;
                    let (li, li_key) = self.start_list_item(item, next, items.len(), key);
                    top.next = next + 1;
                    stack.push(Frame {
                        kind: FrameKind::ListItem { li, blocks: &item.blocks, key: li_key, depth },
                        next: 0,
                        children: Vec::with_capacity(item.blocks.len()),
                    });
                    continue;
                }
                _ => None,
            };

            if let Some((block, block_key, depth)) = next_block {
                top.next = next + 1;
                if depth < MAX_MARKDOWN_DEPTH {
                    match block {
                        MarkdownBlock::BlockQuote { blocks, .. } => {
                            stack.push(Frame {
                                kind: FrameKind::BlockQuote { blocks, key: block_key, depth },
                                next: 0,
                                children: Vec::with_capacity(blocks.len()),
                            });
                            continue;
                        }
                        MarkdownBlock::List { items, .. } => {
                            stack.push(Frame {
                                kind: FrameKind::List { items, key: block_key, depth },
                                next: 0,
                                children: Vec::with_capacity(items.len()),
                            });
                            continue;
                        }
                        _ => {}
                    }
                }
                let leaf = self.render_leaf_block(block, block_key, depth);
                top.children.push(leaf);
                continue;
            }

            let finished = stack.pop().expect("top frame present");
            let built = match finished.kind {
                FrameKind::Document { .. } => return root.children(finished.children),
                FrameKind::BlockQuote { key, .. } => {
                    self.attach_block_key(col().role("blockquote").children(finished.children), key)
                }
                FrameKind::List { key, .. } => {
                    self.attach_block_key(col().role("list").children(finished.children), key)
                }
                FrameKind::ListItem { li, .. } => li.child(col().children(finished.children)),
            };
            stack.last_mut().expect("parent frame present").children.push(built);
        }

        root
    }

    fn attach_block_key(&self, mut node: El, block_key: String) -> El {
        if !self.key.is_empty() && node.key_ref().is_none() {
            node = node.key(block_key);
        }
        node
    }

    fn highlights_for(&self, source: Range<usize>) -> Vec<MarkdownHighlight> {
        match &self.highlights {
            Some(h) => h.block_highlights(&self.highlight_prefix, source),
            None => Vec::new(),
        }
    }

    fn render_leaf_block(&self, block: &MarkdownBlock, block_key: String, depth: usize) -> El {
        if depth >= MAX_MARKDOWN_DEPTH {
            return self.attach_block_key(col(), block_key);
        }
        let hl = self.highlights_for(block.source());
        let node = match block {
            MarkdownBlock::Heading { level, inlines, id, .. } => {
                let inner = match &self.heading_slot {
                    Some(slot) => slot(*level, inlines, id.as_deref(), &hl),
                    None => text(MarkdownInline::plain_text(inlines)),
                };
                aria_markdown_heading(self.wire_links(inner), *level)
            }
            MarkdownBlock::Paragraph { inlines, .. } => {
                let inner = match &self.paragraph_slot {
                    Some(slot) => slot(inlines, &hl),
                    None => self.default_inlines(inlines),
                };
                self.wire_links(inner)
            }
            MarkdownBlock::CodeBlock { language, code, source } => {
                let ctx = CodeBlockCtx {
                    language: language.as_deref(),
                    code,
                    source: source.clone(),
                    highlights: &hl,
                };
                match &self.code_slot {
                    Some(slot) => slot(&ctx),
                    None => text(code.clone()).role("code"),
                }
            }
            MarkdownBlock::DiagramBlock { kind, code, source } => {
                let ctx = DiagramBlockCtx { kind, code, source: source.clone() };
                match &self.diagram_slot {
                    Some(slot) => slot(&ctx),
                    None => el().role("figure").label([kind.as_str(), " diagram"].concat()),
                }
            }
            MarkdownBlock::MathBlock { tex, source } => {
                let ctx = MathBlockCtx { tex, source: source.clone() };
                match &self.math_slot {
                    Some(slot) => slot(&ctx),
                    None => text(tex.clone()).role("figure").label("Math expression"),
                }
            }
            MarkdownBlock::BlockQuote { .. } | MarkdownBlock::List { .. } => {
                unreachable!("container blocks below MAX_MARKDOWN_DEPTH are pushed onto the build stack")
            }
            MarkdownBlock::Table { head, rows, .. } => {
                let col_count = head.len();
                let total_rows = rows.len() + usize::from(!head.is_empty());
                let mut t = col()
                    .role("table")
                    .row_count(total_rows)
                    .column_count(col_count);
                if !head.is_empty() {
                    let hcells: Vec<El> = head
                        .iter()
                        .enumerate()
                        .map(|(ci, cell)| {
                            self.wire_links(text(MarkdownInline::plain_text(cell)))
                                .role("columnheader")
                                .column_index(ci + 1)
                        })
                        .collect();
                    t = t.child(row().role("row").row_index(1).children(hcells));
                }
                for (ri, r) in rows.iter().enumerate() {
                    let cells: Vec<El> = r
                        .iter()
                        .enumerate()
                        .map(|(ci, cell)| {
                            self.wire_links(text(MarkdownInline::plain_text(cell)))
                                .role("cell")
                                .column_index(ci + 1)
                        })
                        .collect();
                    t = t.child(
                        row()
                            .role("row")
                            .row_index(ri + 1 + usize::from(!head.is_empty()))
                            .children(cells),
                    );
                }
                t
            }
            MarkdownBlock::ThematicBreak { .. } => el().role("separator"),
        };

        self.attach_block_key(node, block_key)
    }

    fn default_inlines(&self, inlines: &[MarkdownInline]) -> El {
        if inlines.len() == 1
            && let MarkdownInline::Image { url, alt, title, source } = &inlines[0]
        {
            return self.render_image(&InlineImageCtx {
                url,
                alt,
                title: title.as_deref(),
                source: source.clone(),
            });
        }
        text(MarkdownInline::plain_text(inlines))
    }

    fn start_list_item(
        &self,
        item: &MarkdownListItem,
        item_index: usize,
        total: usize,
        block_key: &str,
    ) -> (El, String) {
        let li_key = format!("{block_key}-li-{item_index}");
        let mut li = row()
            .key(li_key.clone())
            .role("listitem")
            .position_in_set(item_index + 1, total);

        if let Some((state, offset)) = item.task {
            let interactive = self.on_task_toggle.is_some();
            let summary = item
                .blocks
                .first()
                .map(|b| match b {
                    MarkdownBlock::Paragraph { inlines, .. }
                    | MarkdownBlock::Heading { inlines, .. } => {
                        MarkdownInline::plain_text(inlines)
                    }
                    // Blank, so the `filter` below falls through to the one `Task N` label.
                    _ => String::new(),
                })
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| format!("Task {}", item_index + 1));

            let mut box_el = match &self.task_box_slot {
                Some(slot) => slot(state, interactive),
                None => text(state.marker()),
            };
            if box_el.key_ref().is_none() {
                box_el = box_el.key(format!("{}-task-{offset}", self.key));
            }
            if let Some(handler) = &self.on_task_toggle {
                let next = if self.three_state_tasks { state.cycle() } else { state.toggle() };
                let cb_press = handler.clone();
                let cb_key = handler.clone();
                box_el = box_el
                    .chain_on_press(TxHandler::from_erased(move |s, tx| {
                        cb_press(s, offset, next, tx);
                    }))
                    .chain_on_key_handler(KeyHandler::from_erased(move |s, ev, tx| {
                        let activate = matches!(&ev.key, Key::Enter)
                            || matches!(&ev.key, Key::Text(t) if t == " ");
                        if activate
                            && !ev.mods.cmd
                            && !ev.mods.ctrl
                            && !ev.mods.alt
                            && !ev.mods.logo
                            && !ev.mods.shift
                        {
                            cb_key(s, offset, next, tx);
                            true
                        } else {
                            false
                        }
                    }));
            }
            box_el = aria_markdown_task(box_el, state, summary, interactive);
            li = li.child(box_el);
        }

        (li, li_key)
    }
}
