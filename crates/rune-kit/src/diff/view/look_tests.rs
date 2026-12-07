use rune::color::hex;
use rune::{Cx, El, Env, Runtime, col};

use super::*;
use crate::diff::{DiffState, FileDiff};

#[test]
fn diff_look_defaults_keep_distinct_icon_and_fg_and_overrides_bump_version() {
    for dark in [false, true] {
        let mut k = Kit::neutral(dark);
        let ok_icon = hex("#16a34a").unwrap();
        let ok_fg = hex("#4ade80").unwrap();
        let bad_icon = hex("#dc2626").unwrap();
        let bad_fg = hex("#f87171").unwrap();
        k.c.success.icon = ok_icon;
        k.c.success.fg = ok_fg;
        k.c.danger.icon = bad_icon;
        k.c.danger.fg = bad_fg;

        let base = Look::new(&k, LookSpec::default());
        assert_eq!(base.add.bar, ok_icon);
        assert_eq!(base.add.count, ok_fg);
        assert_eq!(base.add.line, tint(k.c.bg_base, ok_icon, if dark { 0.13 } else { 0.1 }));
        assert_eq!(base.add.gutter, tint(k.c.bg_base, ok_icon, if dark { 0.2 } else { 0.17 }));
        assert_eq!(base.add.word, tint(k.c.bg_base, ok_icon, if dark { 0.32 } else { 0.27 }));
        assert_eq!(base.add.number, tint(k.c.text_muted, ok_icon, 0.7));
        assert_eq!(base.del.bar, bad_icon);
        assert_eq!(base.del.count, bad_fg);
        assert_eq!(base.del.line, tint(k.c.bg_base, bad_icon, if dark { 0.13 } else { 0.1 }));

        // Setting roles.added to ok_icon keeps bar identical while shifting count from ok_fg to ok_icon;
        // version must still change so memoised rows/headers refresh.
        let mut same_bar = k.clone();
        same_bar.roles.added = Some(ok_icon);
        let same_bar_look = Look::new(&same_bar, LookSpec::default());
        assert_eq!(same_bar_look.add.bar, ok_icon);
        assert_eq!(same_bar_look.add.count, ok_icon);
        assert_ne!(same_bar_look.version, base.version);

        // Distinct custom added/removed colours recolour every tint, count, syntax slot, and version.
        let custom_add = hex("#06b6d4").unwrap();
        let custom_del = hex("#d946ef").unwrap();
        let mut custom = k.clone();
        custom.roles.added = Some(custom_add);
        custom.roles.removed = Some(custom_del);
        let custom_look = Look::new(&custom, LookSpec::default());
        assert_eq!(custom_look.add.bar, custom_add);
        assert_eq!(custom_look.add.count, custom_add);
        assert_eq!(custom_look.add.line, tint(k.c.bg_base, custom_add, if dark { 0.13 } else { 0.1 }));
        assert_eq!(custom_look.add.gutter, tint(k.c.bg_base, custom_add, if dark { 0.2 } else { 0.17 }));
        assert_eq!(custom_look.add.word, tint(k.c.bg_base, custom_add, if dark { 0.32 } else { 0.27 }));
        assert_eq!(custom_look.add.number, tint(k.c.text_muted, custom_add, 0.7));
        assert_eq!(custom_look.del.bar, custom_del);
        assert_eq!(custom_look.del.count, custom_del);
        assert_eq!(custom_look.del.line, tint(k.c.bg_base, custom_del, if dark { 0.13 } else { 0.1 }));
        assert_eq!(custom_look.syntax.color(crate::syntax::Syntax::Inserted), custom_add);
        assert_eq!(custom_look.syntax.color(crate::syntax::Syntax::Deleted), custom_del);
        assert_ne!(custom_look.version, base.version);
    }
}

#[test]
fn rendered_diff_view_paints_custom_added_and_removed_role_bars() {
    struct App {
        diff: DiffState,
        added: Option<Color>,
        removed: Option<Color>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut k = Kit::neutral(true);
        k.roles.added = s.added;
        k.roles.removed = s.removed;
        col().w_full().h_full().child(DiffView::new(|a: &App| &a.diff, |a: &mut App| &mut a.diff).build(s, &k))
    }

    fn has_color(rt: &Runtime<App>, c: Color) -> bool {
        rt.instances.iter().any(|inst| {
            (inst.fill[0] - c.r).abs() < 1e-3
                && (inst.fill[1] - c.g).abs() < 1e-3
                && (inst.fill[2] - c.b).abs() < 1e-3
                && (inst.fill[3] - c.a).abs() < 1e-3
        })
    }

    let custom_add = hex("#06b6d4").unwrap();
    let custom_del = hex("#d946ef").unwrap();
    let files = vec![FileDiff::from_texts("src/lib.rs", "let old = 1;\n", "let new = 2;\n")];
    let mut rt = Runtime::new(
        App { diff: DiffState::new(files), added: None, removed: None },
        view,
        (600.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.set_srgb_blend(false);
    rt.frame(0.0);
    for _ in 0..40 {
        rt.frame(1.0 / 60.0);
    }
    assert!(!has_color(&rt, custom_add));
    assert!(!has_color(&rt, custom_del));

    rt.state.added = Some(custom_add);
    rt.state.removed = Some(custom_del);
    rt.invalidate();
    for _ in 0..40 {
        rt.frame(1.0 / 60.0);
    }
    assert!(has_color(&rt, custom_add), "added bar must adopt roles.added (instances={})", rt.instances.len());
    assert!(has_color(&rt, custom_del), "removed bar must adopt roles.removed (instances={})", rt.instances.len());
}