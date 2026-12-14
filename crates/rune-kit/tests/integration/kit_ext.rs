//! Integration tests verifying `KitExt` / `KitExtensions` canonical `TypeId` parity across
//! `rune_kit`, `rune_kit_core`, and `rune_theme_opencode`.

use std::any::TypeId;
use std::borrow::Cow;
use std::cell::Cell;
use std::rc::Rc;

use rune::{Color, Cx, Env, Runtime, col, memo, text};
use rune_kit::{KitCx, KitTheme};

const CUSTOM_BG: Color = Color { r: 0.12, g: 0.24, b: 0.36, a: 1.0 };
const CUSTOM_FG: Color = Color { r: 0.92, g: 0.94, b: 0.98, a: 1.0 };

#[derive(Clone, Debug, PartialEq)]
struct ThirdPartyTokens {
    bg: Color,
    fg: Color,
    radius: f32,
}

impl rune_kit::KitExt for ThirdPartyTokens {
    fn derive(kit: &rune_kit::Kit) -> Self {
        Self { bg: kit.c.layer_02, fg: kit.c.text_base, radius: kit.radius.md }
    }
}

fn read_via_core<T: rune_kit_core::KitExt>(kit: &rune_kit_core::Kit) -> Cow<'_, T> {
    kit.ext::<T>()
}

#[test]
fn kit_ext_shares_canonical_type_ids_across_facade_core_and_opencode_theme() {
    assert_eq!(TypeId::of::<rune_kit::Kit>(), TypeId::of::<rune_kit_core::Kit>());
    assert_eq!(
        TypeId::of::<rune_kit::KitExtensions>(),
        TypeId::of::<rune_kit_core::KitExtensions>(),
    );

    let custom = ThirdPartyTokens { bg: CUSTOM_BG, fg: CUSTOM_FG, radius: 11.0 };

    for dark in [false, true] {
        let base: &'static rune_kit::Kit = rune_theme_opencode::kit(dark);
        let derived_facade = base.ext::<ThirdPartyTokens>();
        let derived_core = read_via_core::<ThirdPartyTokens>(base);
        assert!(matches!(derived_facade, Cow::Owned(_)));
        assert!(matches!(derived_core, Cow::Owned(_)));
        assert_eq!(derived_facade, derived_core);
        assert_eq!(derived_facade.bg, base.c.layer_02);
        assert_eq!(derived_facade.fg, base.c.text_base);
        assert_eq!(derived_facade.radius, base.radius.md);

        let themed = base.with_ext(custom.clone());
        let from_facade = themed.ext::<ThirdPartyTokens>();
        let from_core = read_via_core::<ThirdPartyTokens>(&themed);
        assert_eq!(from_facade, Cow::Borrowed(&custom));
        assert_eq!(from_core, Cow::Borrowed(&custom));
        assert!(std::ptr::eq(&*from_facade, &*from_core));
    }
}

#[test]
fn opencode_kit_theme_with_ext_propagates_through_cx_and_invalidates_memos() {
    let custom = ThirdPartyTokens { bg: CUSTOM_BG, fg: CUSTOM_FG, radius: 10.0 };
    let base_theme = KitTheme::new(|env| rune_theme_opencode::kit(env.dark).clone());
    let custom_theme = base_theme.with_ext(custom);
    assert_ne!(custom_theme.id(), base_theme.id());

    struct State {
        theme: KitTheme,
        builds: Rc<Cell<u32>>,
        seen_bg: Rc<Cell<Color>>,
    }

    let builds = Rc::new(Cell::new(0));
    let seen_bg = Rc::new(Cell::new(Color::BLACK));
    let mut rt = Runtime::new(
        State { theme: base_theme, builds: builds.clone(), seen_bg: seen_bg.clone() },
        |s: &State, cx: &mut Cx<State>| {
            cx.with_kit(&s.theme, |cx| {
                let kit = cx.kit();
                let tok = kit.ext::<ThirdPartyTokens>();
                let bg = tok.bg;
                s.seen_bg.set(bg);
                let b = s.builds.clone();
                col().child(memo("opencode-ext", 0, move || {
                    b.set(b.get() + 1);
                    text("ext").color(bg)
                }))
            })
        },
        (200.0, 80.0),
        Env::new(true, 1.0),
    );

    rt.frame(0.0);
    assert_eq!(builds.get(), 1);
    assert_eq!(seen_bg.get(), rune_theme_opencode::kit(true).c.layer_02);

    rt.update(move |s, _| s.theme = custom_theme);
    rt.frame(1.0 / 60.0);
    assert_eq!(builds.get(), 2);
    assert_eq!(seen_bg.get(), CUSTOM_BG);
}

#[test]
fn external_theme_struct_update_from_neutral_and_ext_override_compiles() {
    let base = rune_kit::Kit::neutral(true);
    let mut c = base.c;
    c.bg_base = CUSTOM_BG;
    c.text_base = CUSTOM_FG;
    let radius = rune_kit::Radius { md: 12.0, ..base.radius };
    let custom = ThirdPartyTokens { bg: CUSTOM_BG, fg: CUSTOM_FG, radius: 12.0 };

    let via_facade = rune_kit::Kit { c, radius, ..rune_kit::Kit::neutral(true) }.with_ext(custom.clone());
    assert!(via_facade.dark);
    assert_eq!(via_facade.c.bg_base, CUSTOM_BG);
    assert_eq!(via_facade.c.text_base, CUSTOM_FG);
    assert_eq!(via_facade.radius.md, 12.0);
    assert_eq!(via_facade.radius.sm, base.radius.sm);
    assert_eq!(via_facade.ext::<ThirdPartyTokens>(), Cow::Borrowed(&custom));
    assert_eq!(read_via_core::<ThirdPartyTokens>(&via_facade), Cow::Borrowed(&custom));
    assert!(std::ptr::eq(&*via_facade.ext::<ThirdPartyTokens>(), &*read_via_core::<ThirdPartyTokens>(&via_facade)));

    let via_core = rune_kit_core::Kit { c, radius, ..rune_kit_core::Kit::neutral(false) }.with_ext(custom.clone());
    assert!(!via_core.dark);
    assert_eq!(via_core.c.bg_base, CUSTOM_BG);
    assert_eq!(via_core.radius.md, 12.0);
    assert_eq!(via_core.ext::<ThirdPartyTokens>(), Cow::Borrowed(&custom));
    let _button = rune_kit::Button::new("Save").build(&via_core);
}
