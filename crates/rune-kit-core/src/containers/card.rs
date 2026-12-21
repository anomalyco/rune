//! Card (`@opencode/ui` components/card): a left accent rule, a title with an icon, a
//! description and actions.

use rune::{Color, El, Icon, col, el, icon, row, text};

use crate::Kit;

pub struct Card {
    accent: Option<Color>,
    title: Option<(String, Option<&'static Icon>)>,
    description: Option<String>,
    actions: Vec<El>,
    children: Vec<El>,
}

impl Card {
    pub fn new() -> Card {
        Card { accent: None, title: None, description: None, actions: Vec::new(), children: Vec::new() }
    }
    /// The accent rule and title icon colour (default `icon_base`); variants pass a state colour.
    pub fn accent(mut self, c: Color) -> Self {
        self.accent = Some(c);
        self
    }
    /// A title with a leading 14 point icon (`None` draws a faint dash placeholder).
    pub fn title(mut self, t: impl Into<String>, i: Option<&'static Icon>) -> Self {
        self.title = Some((t.into(), i));
        self
    }
    pub fn description(mut self, d: impl Into<String>) -> Self {
        self.description = Some(d.into());
        self
    }
    pub fn action(mut self, a: El) -> Self {
        rune::el::pool::push_child(&mut self.actions, a);
        self
    }
    pub fn child(mut self, c: El) -> Self {
        rune::el::pool::push_child(&mut self.children, c);
        self
    }

    /// The root is unkeyed. Its inner keys (`rule`, `body`, ...) are scoped under it, so sibling
    /// cards never collide; key the result (`.build(k).key(id)`) when cards can reorder.
    pub fn build(self, k: &Kit) -> El {
        let mut this = self;
        let c = &k.c;
        let accent = this.accent.unwrap_or(c.icon_base);
        let has_title = this.title.is_some();
        // The 2 point accent rule runs 8 points in from the card's top and bottom edges; the
        // copy sits in the card's 10/12/10/10 padding beside it.
        let rule = el().key("rule").w(2.0).mt(8.0).mb(8.0).radius(2.0).fill(accent).a11y_hidden();
        let mut root = col().key("body").grow(1.0).shrink().pt(10.0).pb(10.0).pl(8.0).pr(12.0);
        let body_children = usize::from(has_title)
            + usize::from(this.description.is_some())
            + this.children.len()
            + usize::from(!this.actions.is_empty());
        root.reserve_children_pooled(body_children);
        if has_title {
            root = root.gap(8.0);
        }
        let mut indent = 0.0;
        let mut label = None;
        if let Some((t, i)) = this.title.take() {
            let (glyph, color) = match i {
                Some(i) => (i, accent),
                None => (k.glyph.dash, c.text_faint),
            };
            indent = 16.0 + 8.0;
            label = Some(t.clone());
            root = root.child(
                row()
                    .key("title")
                    .gap(8.0)
                    .center_y()
                    .child(el().size(k.text_size(16.0), k.text_size(16.0)).center().child(icon(glyph, k.text_size(14.0)).color(color)).a11y_hidden())
                    .child(text(t).font(k.ty.body_medium).color(c.text_base)),
            );
        }
        if let Some(d) = this.description.take() {
            root = root.child(text(d).key("description").font(k.ty.body).color(c.text_muted).wrap().w_full());
        }
        if !this.children.is_empty() {
            root = root.children(this.children.drain(..));
        }
        if this.children.capacity() != 0 {
            rune::el::pool::recycle_children(std::mem::take(&mut this.children));
        }
        if !this.actions.is_empty() {
            root = root.child(row().key("actions").pl(indent).gap(8.0).children(this.actions.drain(..)));
        }
        if this.actions.capacity() != 0 {
            rune::el::pool::recycle_children(std::mem::take(&mut this.actions));
        }
        let mut card = row().role("group").w_full().items_stretch().radius(k.radius.md).child(rule).child(root);
        if let Some(l) = label {
            card = card.label(l);
        }
        card
    }
}

impl Drop for Card {
    fn drop(&mut self) {
        if self.children.capacity() != 0 {
            rune::el::pool::recycle_children(std::mem::take(&mut self.children));
        }
        if self.actions.capacity() != 0 {
            rune::el::pool::recycle_children(std::mem::take(&mut self.actions));
        }
    }
}

impl Default for Card {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn card_build_and_drop_reuse_pooled_children_and_actions() {
        rune::el::pool::clear_pool();
        let k = Kit::neutral(true);

        let mut card = Card::new().title("Title", None).description("Desc").action(el().key("a0"));
        for i in 0..8 {
            card = card.child(el().key(format!("c{i}")));
        }
        let children_ptr = card.children.as_ptr().addr();
        let children_cap = card.children.capacity();
        let built = card.build(&k);
        assert_eq!(built.children[1].children.len(), 11);
        assert!(built.children[1].children.capacity() >= 11);
        let mut probe_children = el();
        probe_children.reserve_children_pooled(children_cap);
        assert_eq!(probe_children.children.as_ptr().addr(), children_ptr);
        drop(probe_children);
        drop(built);

        rune::el::pool::clear_pool();
        let mut unbuilt = Card::new().action(el());
        for _ in 0..6 {
            unbuilt = unbuilt.child(el());
        }
        let c_ptr = unbuilt.children.as_ptr().addr();
        let c_cap = unbuilt.children.capacity();
        let a_ptr = unbuilt.actions.as_ptr().addr();
        let a_cap = unbuilt.actions.capacity();
        drop(unbuilt);

        let mut probe_c = el();
        probe_c.reserve_children_pooled(c_cap);
        assert_eq!(probe_c.children.as_ptr().addr(), c_ptr);
        let mut probe_a = el();
        probe_a.reserve_children_pooled(a_cap);
        assert_eq!(probe_a.children.as_ptr().addr(), a_ptr);
        drop(probe_c);
        drop(probe_a);
        rune::el::pool::clear_pool();
    }
}
