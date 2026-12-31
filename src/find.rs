use std::time::Duration;

use rune::tok;
use rune::{El, Key, KeyEvent, TextEdit, Tx, row, text, text_input};

use crate::app::field_shortcut;
use crate::state::State;
use crate::ui::pill;
use benches_core::session::Session;

const FIND_WIDTH: f32 = 180.0;

/// The find bar over the focused terminal. The actor searches; this only holds the query.
#[derive(Default)]
pub(crate) struct Find {
    pub(crate) edit: TextEdit,
    pub(crate) open: bool,
    /// The session searching, which stops when keys move to another.
    pub(crate) session: u64,
    /// The query the session has, so a poll sends only changes.
    sent: String,
}

impl State {
    fn find_session(&self) -> Option<&Session> {
        self.workspace
            .sessions()
            .find(|session| session.id() == self.find.session)
    }
}

pub(crate) fn open_find(state: &mut State, tx: &mut Tx) {
    let Some(session) = state.session().map(Session::id) else {
        return;
    };
    if !state.find.open {
        prefill_from_other_apps(state, tx);
    }
    state.find.session = session;
    state.find.open = true;
    tx.focus("find-input", false);
}

/// Mac apps share the text last searched for. It arrives a frame or more later, so it gives way to
/// typing, and is selected for typing to replace.
fn prefill_from_other_apps(state: &State, tx: &mut Tx) {
    let before = state.find.edit.text.clone();
    tx.read_find(move |state: &mut State, shared, _| {
        let Some(shared) = shared.filter(|shared| !shared.contains(['\n', '\r'])) else {
            return;
        };
        let edit = &mut state.find.edit;
        if state.find.open && edit.text == before {
            edit.anchor = 0;
            edit.focus = shared.len();
            edit.text = shared;
        }
    });
}

fn close_find(state: &mut State) {
    state.find.open = false;
    state.find.sent.clear();
    if let Some(session) = state.find_session() {
        session.search(String::new());
    }
}

fn send_query(state: &mut State) -> bool {
    if state.find.sent == state.find.edit.text {
        return false;
    }
    state.find.sent.clone_from(&state.find.edit.text);
    if let Some(session) = state.find_session() {
        session.search(state.find.sent.clone());
    }
    true
}

/// Sends typing to the session, and closes the bar once keys are elsewhere.
pub(crate) fn poll_find(state: &mut State, active: Option<u64>) -> bool {
    if !state.find.open {
        return false;
    }
    if active != Some(state.find.session) {
        close_find(state);
        return true;
    }
    send_query(state)
}

fn step(state: &mut State, older: bool, tx: &mut Tx) {
    send_query(state);
    if !state.find.sent.is_empty() {
        tx.copy_find(state.find.sent.clone());
    }
    if let Some(session) = state.find_session() {
        session.search_step(older);
    }
}

fn find_key(state: &mut State, event: &KeyEvent, tx: &mut Tx) -> bool {
    match event.key {
        Key::Escape => close_find(state),
        Key::Enter => step(state, !event.mods.shift, tx),
        _ if field_shortcut(state, event, tx) => {}
        _ => {
            // A poll after the edit lands sends the query.
            tx.wake_after(Duration::ZERO);
            return false;
        }
    }
    true
}

pub(crate) fn view(state: &State, theme: &tok::Theme) -> Option<El> {
    let session = state.session().filter(|_| state.find.open)?;
    let count = match session.grid().found {
        Some(found) if found.total == 0 => "No results".to_owned(),
        Some(found) => format!(
            "{}/{}",
            found.selected.map_or(0, |index| index + 1),
            found.total
        ),
        None => String::new(),
    };
    let button = |key: &str, label: &str, glyph: &str| {
        pill(theme, key.to_owned(), glyph, false, None)
            .label(label)
            .px(6.0)
            .py(2.0)
            .preserve_focus_on_press(true)
    };
    Some(
        row()
            .key("find")
            .pin(None, Some(12.0), Some(12.0), None)
            .gap(8.0)
            .items_center()
            .px(10.0)
            .py(6.0)
            .radius(6.0)
            .fill(theme.card)
            .border(1.0, theme.card_border)
            .child(
                text_input(&state.find.edit, tok::type_::BODY)
                    .key("find-input")
                    .label("Find")
                    .single_line()
                    .w(FIND_WIDTH)
                    .color(theme.text)
                    .on_edit(|state: &mut State| &mut state.find.edit)
                    .on_input_key(find_key),
            )
            .child(
                text(count)
                    .key("find-count")
                    // Rune never calibrates the input beside it.
                    .calibrate_baseline(false)
                    .color(theme.text_secondary),
            )
            .child(
                row()
                    .child(
                        button("find-older", "Older match", "↑")
                            .on_press(|state: &mut State, tx: &mut Tx| step(state, true, tx)),
                    )
                    .child(
                        button("find-newer", "Newer match", "↓")
                            .on_press(|state: &mut State, tx: &mut Tx| step(state, false, tx)),
                    )
                    .child(button("find-close", "Close find", "×").on_press(close_find)),
            ),
    )
}

#[cfg(test)]
mod tests {
    use crate::keymap::{Command, TAB_DIGIT};
    use crate::state::State;
    use crate::test_support::*;
    use rune::clipboard::MemoryClipboard;
    use rune::{Key, Mods, Runtime};

    #[test]
    fn command_f_opens_the_find_bar_and_escape_closes_it() {
        let mut runtime = workspace_runtime();
        press_command(&mut runtime, Command::Find);
        runtime.frame(2.0 / 60.0);
        assert!(runtime.find("find").is_some());
        press(&mut runtime, Key::Escape, Mods::default());
        runtime.frame(3.0 / 60.0);
        assert!(runtime.find("find").is_none());
        assert!(!runtime.state.find.open);
    }

    #[test]
    fn the_find_buttons_keep_the_field_focused_until_closed() {
        let mut runtime = workspace_runtime();
        press_command(&mut runtime, Command::Find);
        runtime.frame(2.0 / 60.0);
        click(&mut runtime, "find-older");
        click(&mut runtime, "find-newer");
        press(&mut runtime, Key::Text("ab".into()), Mods::default());
        assert_eq!(runtime.state.find.edit.text, "ab");
        click(&mut runtime, "find-close");
        assert!(!runtime.state.find.open);
    }

    #[test]
    fn typing_goes_to_the_find_bar_not_the_terminal() {
        let mut runtime = workspace_runtime();
        press_command(&mut runtime, Command::Find);
        runtime.frame(2.0 / 60.0);
        press(&mut runtime, Key::Text("ab".into()), Mods::default());
        assert_eq!(runtime.state.find.edit.text, "ab");
    }

    /// The find bar, opened while other apps last searched for `shared`.
    fn find_with_shared(shared: &str) -> (Runtime<State>, MemoryClipboard) {
        let mut runtime = workspace_runtime();
        let clipboard = rune::clipboard::memory();
        clipboard.set_find_text(shared);
        runtime.use_clipboard(&clipboard);
        press_command(&mut runtime, Command::Find);
        runtime.frame(2.0 / 60.0);
        runtime.frame(3.0 / 60.0);
        (runtime, clipboard)
    }

    #[test]
    fn find_opens_with_the_text_other_apps_searched_for_ready_to_replace() {
        let (mut runtime, _) = find_with_shared("shared");
        assert_eq!(runtime.state.find.edit.text, "shared");
        press(&mut runtime, Key::Text("ab".into()), Mods::default());
        assert_eq!(runtime.state.find.edit.text, "ab");
    }

    #[test]
    fn find_ignores_shared_text_of_several_lines() {
        let (runtime, _) = find_with_shared("one\ntwo");
        assert_eq!(runtime.state.find.edit.text, "");
    }

    #[test]
    fn stepping_through_matches_shares_the_query_but_typing_does_not() {
        let (mut runtime, clipboard) = find_with_shared("shared");
        press(&mut runtime, Key::Text("ab".into()), Mods::default());
        runtime.frame(4.0 / 60.0);
        assert_eq!(clipboard.find_text().as_deref(), Some("shared"));
        press(&mut runtime, Key::Enter, Mods::default());
        runtime.frame(5.0 / 60.0);
        assert_eq!(clipboard.find_text().as_deref(), Some("ab"));
    }

    #[test]
    fn the_find_bar_closes_when_keys_move_to_another_tab() {
        let mut runtime = workspace_runtime();
        runtime.state.started = true;
        press_command(&mut runtime, Command::Find);
        runtime.frame(2.0 / 60.0);
        press_chord(&mut runtime, &format!("{}2", TAB_DIGIT.here()));
        runtime.frame(3.0 / 60.0);
        assert!(runtime.find("find").is_none());
        assert_eq!(runtime.state.find.edit.text, "");
    }
}
