//! The file icons of Desktop's file trees and file lists (Files, Review, the files filter): the
//! monochrome "complete" set of `@pierre/trees`, which Desktop draws in `--v2-icon-icon-muted` and,
//! on the selected row, in the file type's colour (`file-tree.css`). Folders show only the
//! [`CHEVRON`], turned a quarter clockwise while open.
//!
//! ```
//! # use rune::icon;
//! # use rune_theme_opencode::{kit, tree_icons};
//! # struct Node { path: String }
//! # let node = Node { path: "src/main.rs".into() };
//! # let (selected, dark) = (true, true);
//! # let k = kit(dark);
//! let t = tree_icons::file(&node.path);
//! # let _ =
//! icon(t.icon(), 16.0).color(if selected { t.color(dark) } else { k.c.icon_muted })
//! # ;
//! ```

mod catalog;

use std::borrow::Cow;

use rune::{Color, Icon, TextStyle};
use rune_kit_core::{Kit, TreeItem, TreeStyle};

use crate::{
    V2_BORDER_BORDER_MUTED, V2_ICON_ICON_MUTED, V2_OVERLAY_SIMPLE_OVERLAY_HOVER, V2_OVERLAY_SIMPLE_OVERLAY_PRESSED,
    V2_TEXT_TEXT_BASE, V2_TEXT_TEXT_MUTED, kit_color,
};

/// A folder row's disclosure (`outline-chevron-right`, 16 points), drawn 1 point low.
pub static CHEVRON: &Icon = &crate::icons::OUTLINE_CHEVRON_RIGHT;

/// A file's icon in a file tree and its type (`typescript`, `json`, `default`).
#[derive(Clone, Copy, Debug)]
pub struct TreeIcon {
    token: &'static str,
}

impl TreeIcon {
    pub fn icon(&self) -> &'static Icon {
        catalog::icon(self.token)
    }
    /// The file type, as `@pierre/trees` names it (`data-icon-token`).
    pub fn token(&self) -> &'static str {
        self.token
    }
    /// The type's colour for one appearance (`--trees-file-icon-color-<token>`), which a selected
    /// row draws its icon in.
    pub fn color(&self, dark: bool) -> Color {
        let (light, night) = catalog::tint(self.token);
        let rgb = if dark { night } else { light };
        Color::srgba((rgb << 8) | 0xff)
    }
}

/// The icon for a file at `path` (`/` or `\` separated, or just a name): its whole name first
/// (`bun.lock`, `Dockerfile`), then each dotted suffix from the first dot (`config.ts`, then `ts`),
/// `.tsx` and `.jsx` as React and `.scss` and `.sass` as Sass, else the plain file.
pub fn file(path: &str) -> TreeIcon {
    let raw = path.rsplit(['/', '\\']).find(|s| !s.is_empty()).unwrap_or("");
    let name: Cow<'_, str> = if raw.bytes().all(|b| b.is_ascii() && !b.is_ascii_uppercase()) {
        Cow::Borrowed(raw)
    } else if raw.is_ascii() {
        // Same result as `to_lowercase` on ASCII, without the per-char Unicode case table walk.
        Cow::Owned(raw.to_ascii_lowercase())
    } else {
        Cow::Owned(raw.to_lowercase())
    };
    let suffix = || {
        name.match_indices('.')
            .map(|(i, _)| &name[i + 1..])
            .find_map(|s| catalog::complete_override(s).or_else(|| catalog::by_extension(s)))
    };
    TreeIcon { token: catalog::by_file_name(&name).or_else(suffix).unwrap_or("default") }
}

/// Desktop's file tree rows (`pierre-tree.tsx` over `@pierre/trees`): 28 points tall with 8 at
/// the ends, 6 between the chevron or icon and the name, 21.5 per level, 6-point corners, 12-point
/// medium names in `text-muted` (`text-base` and the pressed overlay when selected, the hover
/// overlay under the pointer), chevron-only folders with the chevron 1 point low, guides at 0.75
/// only while the pointer is over the tree, and long names fading out over 16 points.
pub fn style(k: &Kit) -> TreeStyle {
    let c = |idx| kit_color(k.dark, idx);
    let mut s = TreeStyle::from_kit(k)
        .hover(c(V2_OVERLAY_SIMPLE_OVERLAY_HOVER))
        .gap(6.0)
        .radius(6.0)
        .label(TextStyle::new(12.0, 500.0).lh(28.0), c(V2_TEXT_TEXT_MUTED), c(V2_TEXT_TEXT_BASE))
        .fade_long_labels(16.0)
        .chevron_only_folders(true)
        .chevron(&crate::icons::CHEVRON_DOWN)
        .chevron_nudge(1.0)
        .chevron_colors(c(V2_ICON_ICON_MUTED), c(V2_TEXT_TEXT_BASE))
        .guides_on_hover(0.75);
    (s.row_height, s.indent, s.padding) = (28.0, 21.5, 8.0);
    let border_muted = c(V2_BORDER_BORDER_MUTED);
    s.guide = border_muted.alpha(border_muted.a * 0.5);
    s.selected = c(V2_OVERLAY_SIMPLE_OVERLAY_PRESSED);
    s
}

/// A file tree row as Desktop draws it under [`style`]: the name, and for a file its icon in
/// `icon-muted`, or in its type's colour while selected. Folders show only the chevron.
pub fn item(name: &str, path: &str, folder: bool, selected: bool, dark: bool) -> TreeItem {
    let item = TreeItem::new(name);
    if folder {
        return item;
    }
    let t = file(path);
    let color = if selected { t.color(dark) } else { kit_color(dark, V2_ICON_ICON_MUTED) };
    item.icon(t.icon()).icon_color(color)
}

/// Every file type with an icon of its own, for a gallery.
pub fn all() -> impl Iterator<Item = TreeIcon> {
    catalog::TOKENS.iter().map(|&token| TreeIcon { token })
}

#[cfg(test)]
mod tests {
    use rune::{Color, TextStyle};
    use rune_kit_core::{Kit, TreeItem, TreeRow, TreeStyle};

    use super::{TreeIcon, all, catalog, file, item, style};

    fn bits(c: Color) -> [u32; 4] {
        [c.r.to_bits(), c.g.to_bits(), c.b.to_bits(), c.a.to_bits()]
    }

    fn built_icon_color(ti: TreeItem, k: &Kit, selected: bool, s: &TreeStyle) -> Option<Color> {
        let row = TreeRow::new("row", 0).selected(selected);
        ti.build(k, &row, s)
            .children
            .iter()
            .find(|child| child.key_ref() == Some("icon"))
            .and_then(|child| child.vis.cold.icon.as_ref())
            .map(|(_, color)| *color)
    }

    #[test]
    fn style_and_item_match_theme_in_both_blend_modes() {
        for dark in [false, true] {
            for srgb in [true, false] {
                rune::theme::with_blend(srgb, || {
                    let t = crate::theme(dark);
                    let neutral = Kit::neutral(dark);
                    for k in [crate::kit(dark), &neutral] {
                        let got = style(k);
                        let mut want = TreeStyle::from_kit(k)
                            .hover(t.color("v2-overlay-simple-overlay-hover"))
                            .gap(6.0)
                            .radius(6.0)
                            .label(
                                TextStyle::new(12.0, 500.0).lh(28.0),
                                t.color("v2-text-text-muted"),
                                t.color("v2-text-text-base"),
                            )
                            .fade_long_labels(16.0)
                            .chevron_only_folders(true)
                            .chevron(&crate::icons::CHEVRON_DOWN)
                            .chevron_nudge(1.0)
                            .chevron_colors(t.color("v2-icon-icon-muted"), t.color("v2-text-text-base"))
                            .guides_on_hover(0.75);
                        (want.row_height, want.indent, want.padding) = (28.0, 21.5, 8.0);
                        let border_muted = t.color("v2-border-border-muted");
                        want.guide = border_muted.alpha(border_muted.a * 0.5);
                        want.selected = t.color("v2-overlay-simple-overlay-pressed");
                        assert_eq!(bits(got.guide), bits(want.guide), "guide dark={dark} srgb={srgb}");
                        assert_eq!(bits(got.selected), bits(want.selected), "selected dark={dark} srgb={srgb}");
                        assert_eq!(format!("{got:?}"), format!("{want:?}"), "style dark={dark} srgb={srgb}");
                    }

                    let row_style = style(&neutral);
                    let muted_row = item("main.rs", "src/main.rs", false, false, dark);
                    let muted = built_icon_color(muted_row, &neutral, false, &row_style).expect("file row icon");
                    assert_eq!(bits(muted), bits(t.color("v2-icon-icon-muted")), "muted dark={dark} srgb={srgb}");

                    let picked_row = item("main.rs", "src/main.rs", false, true, dark);
                    let picked = built_icon_color(picked_row, &neutral, true, &row_style).expect("selected row icon");
                    assert_eq!(bits(picked), bits(file("src/main.rs").color(dark)), "tint dark={dark} srgb={srgb}");

                    let dir_row = item("src", "src", true, false, dark);
                    assert!(built_icon_color(dir_row, &neutral, false, &row_style).is_none());
                });
            }
        }
    }

    #[test]
    fn tints_match_hex_and_shared_bodies_share_address() {
        for icon in all().chain([TreeIcon { token: "__unknown__" }]) {
            let (light, night) = catalog::tint(icon.token());
            for (dark, rgb) in [(false, light), (true, night)] {
                assert_eq!(rgb & 0xff00_0000, 0, "{} dark={dark} overflows 24-bit RGB", icon.token());
                let want = rune::color::hex(&format!("#{rgb:06x}")).expect("valid 6-digit hex");
                assert_eq!(bits(icon.color(dark)), bits(want), "{} dark={dark}", icon.token());
            }
        }
        assert_eq!(bits(file("src/main.rs").color(false)), bits(rune::color::hex("#d47628").unwrap()));
        assert_eq!(bits(file("src/main.rs").color(true)), bits(rune::color::hex("#ffa359").unwrap()));
        assert_eq!(bits(file("unknown.xyz").color(false)), bits(rune::color::hex("#84848a").unwrap()));
        assert_eq!(bits(file("unknown.xyz").color(true)), bits(rune::color::hex("#adadb1").unwrap()));

        let c = file("main.c").icon();
        let cpp = file("main.cpp").icon();
        assert_eq!(c.name, "file-tree-c");
        assert_eq!(cpp.name, "file-tree-cpp");
        assert_eq!(c.body, cpp.body);
        assert!(std::ptr::eq(c.body.as_ptr(), cpp.body.as_ptr()));
    }
}
