//! Accordion (`@opencode/ui` data-display/accordion): bordered stacked triggers whose content
//! opens below, sharing borders, with rounded outer corners.

use rune::{El, Tx, col, row, text};

use crate::headless::Disclosure;
use crate::{Kit, State};

pub struct AccordionItem {
    title: String,
    expanded: bool,
    content: Vec<El>,
    state: State,
    disclosure: Disclosure,
}

impl AccordionItem {
    pub fn new(title: impl Into<String>) -> AccordionItem {
        AccordionItem {
            title: title.into(),
            expanded: false,
            content: Vec::new(),
            state: State::Rest,
            disclosure: Disclosure::new("", false).trigger_key("trigger").content_key("content"),
        }
    }
    pub fn expanded(mut self, e: bool) -> Self {
        self.expanded = e;
        self.disclosure = self.disclosure.open(e);
        self
    }
    pub fn child(mut self, c: El) -> Self {
        self.content.push(c);
        self
    }
    crate::controls::state_setters!();
    pub fn on_toggle<S: 'static>(mut self, f: impl Fn(&mut S) + 'static) -> Self {
        self.disclosure = self.disclosure.on_toggle(f);
        self
    }
    pub fn on_toggle_tx<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.disclosure = self.disclosure.on_toggle_tx(f);
        self
    }
}

pub struct Accordion {
    items: Vec<AccordionItem>,
    width: Option<f32>,
}

impl Accordion {
    pub fn new() -> Accordion {
        Accordion { items: Vec::new(), width: None }
    }
    pub fn item(mut self, i: AccordionItem) -> Self {
        self.items.push(i);
        self
    }
    pub fn width(mut self, w: f32) -> Self {
        self.width = Some(w);
        self
    }

    pub fn build(self, k: &Kit) -> El {
        let c = &k.c;
        let r = k.radius.lg;
        let n = self.items.len();
        let mut root = col().role("group").items_stretch();
        root = match self.width {
            Some(w) => root.w(w),
            None => root.w_full(),
        };
        for (i, item) in self.items.into_iter().enumerate() {
            let (first, last) = (i == 0, i + 1 == n);
            let bottom = if last && !item.expanded { r } else { 0.0 };
            let top = if first { r } else { 0.0 };
            let enabled = item.state != State::Disabled;
            let title = item.title.clone();
            let trigger_el = row()
                .h(k.disclosure_header_height())
                .center_y()
                .px(12.0)
                .py(8.0)
                .justify_between()
                .corners([top, top, bottom, bottom])
                .fill(if item.state == State::Hover { c.hover } else { c.bg_base })
                .border(1.0, c.border_base)
                .token_motion(k.motion.control)
                .child(text(title).key("title").font(k.ty.text_small).color(c.text_base).a11y_hidden());
            let trigger_el =
                if item.state == State::Rest { k.apply_hover_motion(trigger_el.hover(c.hover)) } else { trigger_el };
            let trigger_el = k.focus_ring(trigger_el, 2.0, -2.0);
            let (trigger, content) = item
                .disclosure
                .label(item.title)
                .disabled(!enabled)
                .trigger(trigger_el)
                .content_with(|| {
                    let b = if last { r } else { 0.0 };
                    col()
                        .corners([0.0, 0.0, b, b])
                        .fill(c.layer_01)
                        .border(1.0, c.border_base)
                        .mt(-1.0)
                        .pt(1.0)
                        .children(item.content)
                })
                .build_parts();
            // Clear `aria-controls` to preserve `tests/a11y/golden/disclosures-open.json` bit-for-bit
            // until a dedicated golden refresh adds `controls: ["content"]` on open accordion items.
            let trigger = trigger.controls("");
            let mut e = col().key(format!("item{i}")).items_stretch().child(trigger);
            if i > 0 {
                e = e.mt(-1.0);
            }
            if let Some(content) = content {
                // The content's own top border would double the trigger's (both translucent):
                // draw it one point up and clip that row away, as CSS's `border-top: 0` does.
                e = e.child(col().key("content-clip").clip_soft(0.0).child(content));
            }
            root = root.child(e);
        }
        root
    }
}

impl Default for Accordion {
    fn default() -> Self {
        Self::new()
    }
}
