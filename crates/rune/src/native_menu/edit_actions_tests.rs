use super::*;
use crate::native_menu::{MenuGuard, fire};
use crate::{App, AppSpec, el};

#[derive(Default)]
struct EditorApp {
    subs: TextSubstitutions,
    spellcheck: bool,
}

fn drain<S: 'static>(app: &App<S>, s: &mut S) {
    for update in app.shared.take().updates {
        update(s, &mut Tx::default());
    }
}

#[test]
fn standard_edit_action_selectors_ids_and_labels_round_trip() {
    for (action, selector, id) in [
        (
            StandardEditAction::SmartQuotes,
            "toggleAutomaticQuoteSubstitution:",
            "edit.substitutions.smart-quotes",
        ),
        (
            StandardEditAction::SmartDashes,
            "toggleAutomaticDashSubstitution:",
            "edit.substitutions.smart-dashes",
        ),
        (
            StandardEditAction::TextReplacement,
            "toggleAutomaticTextReplacement:",
            "edit.substitutions.text-replacement",
        ),
        (
            StandardEditAction::CheckSpellingWhileTyping,
            "toggleContinuousSpellChecking:",
            "edit.spelling.check-while-typing",
        ),
    ] {
        assert_eq!(action.selector(), selector);
        assert_eq!(action.id(), id);
        assert_eq!(StandardEditAction::from_selector(selector), Some(action));
    }
    assert_eq!(StandardEditAction::from_selector("unknown:"), None);
}

#[test]
fn substitutions_and_spelling_submenus_dispatch_and_toggle_state() {
    let mut state = EditorApp::default();
    let app = App::new(AppSpec::new(
        "substitutions-menu",
        (100.0, 100.0),
        EditorApp::default,
        |_, _| el(),
    ))
    .menu_item(MenuItem::substitutions_submenu(
        state.subs,
        |s: &mut EditorApp, action, _| {
            action.toggle_substitutions(&mut s.subs);
        },
    ))
    .menu_item(MenuItem::spelling_submenu(
        state.spellcheck,
        |s: &mut EditorApp, _| {
            s.spellcheck = !s.spellcheck;
        },
    ));

    let _guard = MenuGuard::attach(&app.shared, true);
    fire(&app.shared, StandardEditAction::SmartQuotes.id()).unwrap();
    fire(&app.shared, StandardEditAction::SmartDashes.id()).unwrap();
    fire(&app.shared, StandardEditAction::TextReplacement.id()).unwrap();
    fire(&app.shared, StandardEditAction::CheckSpellingWhileTyping.id()).unwrap();
    drain(&app, &mut state);

    assert_eq!(state.subs, TextSubstitutions::PROSE.with_smart_period(false));
    assert!(state.spellcheck);

    // Toggling Smart Quotes again flips only Smart Quotes back off.
    fire(&app.shared, StandardEditAction::SmartQuotes.id()).unwrap();
    drain(&app, &mut state);
    assert!(!state.subs.smart_quotes);
    assert!(state.subs.smart_dashes);
    assert!(state.subs.text_replacement);
}