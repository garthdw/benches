use benches_core::terminal_input::key::{Key as Vt, Mods as VtMods};
use benches_core::terminal_input::mouse;
use rune::{
    Key, KeyEvent, KeyModifierState, KeyPlatform, Mods, Phase, PhysicalKeyCode as Code, Tx,
};

use crate::state::State;
use crate::view::{Pane, pointer_used};
use benches_core::grid::Grid;
use benches_core::session::Session;
use benches_core::terminal_input::{KeyInput, PointerInput, PointerPhase};

pub fn vt_mods(mods: Mods) -> VtMods {
    let mut out = VtMods::empty();
    out.set(VtMods::SHIFT, mods.shift);
    out.set(VtMods::ALT, mods.alt);
    out.set(VtMods::CTRL, mods.ctrl);
    out.set(VtMods::SUPER, mods.logo);
    out
}

pub(crate) fn lock_mods(state: KeyModifierState) -> VtMods {
    let mut out = VtMods::empty();
    out.set(VtMods::CAPS_LOCK, state.caps_lock());
    out.set(VtMods::NUM_LOCK, state.num_lock());
    out
}

fn vt_key(code: Code) -> Vt {
    match code {
        Code::KeyA => Vt::A,
        Code::KeyB => Vt::B,
        Code::KeyC => Vt::C,
        Code::KeyD => Vt::D,
        Code::KeyE => Vt::E,
        Code::KeyF => Vt::F,
        Code::KeyG => Vt::G,
        Code::KeyH => Vt::H,
        Code::KeyI => Vt::I,
        Code::KeyJ => Vt::J,
        Code::KeyK => Vt::K,
        Code::KeyL => Vt::L,
        Code::KeyM => Vt::M,
        Code::KeyN => Vt::N,
        Code::KeyO => Vt::O,
        Code::KeyP => Vt::P,
        Code::KeyQ => Vt::Q,
        Code::KeyR => Vt::R,
        Code::KeyS => Vt::S,
        Code::KeyT => Vt::T,
        Code::KeyU => Vt::U,
        Code::KeyV => Vt::V,
        Code::KeyW => Vt::W,
        Code::KeyX => Vt::X,
        Code::KeyY => Vt::Y,
        Code::KeyZ => Vt::Z,
        Code::Digit0 => Vt::Digit0,
        Code::Digit1 => Vt::Digit1,
        Code::Digit2 => Vt::Digit2,
        Code::Digit3 => Vt::Digit3,
        Code::Digit4 => Vt::Digit4,
        Code::Digit5 => Vt::Digit5,
        Code::Digit6 => Vt::Digit6,
        Code::Digit7 => Vt::Digit7,
        Code::Digit8 => Vt::Digit8,
        Code::Digit9 => Vt::Digit9,
        Code::Space => Vt::Space,
        Code::Minus => Vt::Minus,
        Code::Equal => Vt::Equal,
        Code::BracketLeft => Vt::BracketLeft,
        Code::BracketRight => Vt::BracketRight,
        Code::Backslash => Vt::Backslash,
        Code::Semicolon => Vt::Semicolon,
        Code::Quote => Vt::Quote,
        Code::Comma => Vt::Comma,
        Code::Period => Vt::Period,
        Code::Slash => Vt::Slash,
        Code::Backquote => Vt::Backquote,
        _ => Vt::Unidentified,
    }
}

/// `physical` and `base` are `None` for synthetic keys, which still type their text.
pub fn map_text(text: &str, mods: Mods, physical: Option<Code>, base: Option<char>) -> KeyInput {
    let mut consumed = VtMods::empty();
    if mods.shift && base.is_some() {
        consumed |= VtMods::SHIFT;
    }
    KeyInput {
        key: physical.map_or(Vt::Unidentified, vt_key),
        mods: vt_mods(mods),
        consumed,
        text: (!mods.ctrl && !mods.logo).then(|| text.to_owned()),
        unshifted: base.unwrap_or('\0'),
    }
}

/// Ghostty's default macOS "natural text editing" keybinds, which send fixed bytes instead
/// of an encoded key.
pub(crate) fn line_editing(event: &KeyEvent, platform: KeyPlatform) -> Option<KeyInput> {
    if platform != KeyPlatform::Mac {
        return None;
    }
    let Mods {
        shift,
        cmd,
        alt,
        ctrl,
        ..
    } = event.mods;
    let text = match (&event.key, cmd, alt, shift || ctrl) {
        (Key::Backspace, true, false, false) => "\x15",
        (Key::Left, true, false, false) => "\x01",
        (Key::Right, true, false, false) => "\x05",
        (Key::Left, false, true, false) => "\x1bb",
        (Key::Right, false, true, false) => "\x1bf",
        _ => return None,
    };
    Some(raw_text(text.to_owned()))
}

/// Text sent to the program as it is, whatever keyboard mode it asked for.
pub(crate) fn raw_text(text: String) -> KeyInput {
    KeyInput {
        key: Vt::Unidentified,
        mods: VtMods::empty(),
        consumed: VtMods::empty(),
        text: Some(text),
        unshifted: '\0',
    }
}

/// `None` for keys with no terminal meaning. The app's own shortcuts are taken before this,
/// so any ⌘ chord that gets here goes to the terminal with super set and the encoder decides.
pub fn map_key(event: &KeyEvent, physical: Option<Code>, base: Option<char>) -> Option<KeyInput> {
    if let Some(input) = line_editing(event, KeyPlatform::current()) {
        return Some(input);
    }
    let named = match &event.key {
        Key::Text(text) => return Some(map_text(text, event.mods, physical, base)),
        Key::Command(character) => {
            return Some(map_text(&character.to_string(), event.mods, physical, base));
        }
        Key::Enter => Vt::Enter,
        Key::Backspace => Vt::Backspace,
        Key::Delete => Vt::Delete,
        Key::Left => Vt::ArrowLeft,
        Key::Right => Vt::ArrowRight,
        Key::Up => Vt::ArrowUp,
        Key::Down => Vt::ArrowDown,
        Key::Home => Vt::Home,
        Key::End => Vt::End,
        Key::PageUp => Vt::PageUp,
        Key::PageDown => Vt::PageDown,
        Key::Insert => Vt::Insert,
        Key::Escape => Vt::Escape,
        Key::Tab => Vt::Tab,
        Key::Function(n) => *[
            Vt::F1,
            Vt::F2,
            Vt::F3,
            Vt::F4,
            Vt::F5,
            Vt::F6,
            Vt::F7,
            Vt::F8,
            Vt::F9,
            Vt::F10,
            Vt::F11,
            Vt::F12,
        ]
        .get(usize::from(*n).checked_sub(1)?)?,
        _ => return None,
    };
    Some(KeyInput {
        key: named,
        mods: vt_mods(event.mods),
        consumed: VtMods::empty(),
        text: None,
        unshifted: '\0',
    })
}

pub(crate) fn send_pointer(
    session: Option<&Session>,
    phase: PointerPhase,
    button: Option<mouse::Button>,
    x: f32,
    y: f32,
    mods: Mods,
    focuses: bool,
) {
    if let Some(session) = session {
        session.pointer(PointerInput {
            phase,
            button,
            x,
            y,
            mods: vt_mods(mods),
            focuses,
        });
    }
}

/// The cursor cell in points within the terminal surface, or `None` before the first layout.
pub(crate) fn caret_rect(grid: &Grid) -> Option<[f32; 4]> {
    let (x, y) = grid.caret?;
    let metrics = grid.metrics;
    if metrics.cell_width == 0 {
        return None;
    }
    let origin = metrics.origin([0.0; 4]);
    Some(metrics.to_points(metrics.cell_rect(origin, x, y)))
}

pub(crate) fn pointer_phase(phase: Phase) -> PointerPhase {
    match phase {
        Phase::Down => PointerPhase::Press,
        Phase::Move => PointerPhase::Drag,
        Phase::Up => PointerPhase::Release,
    }
}

/// Pressing a terminal that doesn't have the keys gives it them. Answers whether it did.
pub(crate) fn focus_on_press(
    state: &mut State,
    pane: Pane,
    phase: PointerPhase,
    tx: &mut Tx,
) -> bool {
    let pressed = pane
        .session(&state.workspace)
        .map(Session::id)
        .filter(|_| phase == PointerPhase::Press);
    match pressed {
        Some(session) if state.session().map(Session::id) != Some(session) => {
            state.workspace.reveal(session);
            true
        }
        _ => {
            pointer_used(state, tx);
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use benches_core::grid::new_terminal;
    use benches_core::terminal_input::TerminalInput;

    #[test]
    fn ctrl_c_is_the_physical_c_key_without_text() {
        let input = map_text(
            "c",
            Mods {
                ctrl: true,
                ..Mods::default()
            },
            Some(Code::KeyC),
            Some('c'),
        );
        assert_eq!((input.key, input.text), (Vt::C, None));
        assert!(input.mods.contains(VtMods::CTRL));
    }

    #[test]
    fn a_non_us_layout_keeps_the_physical_key_and_its_own_base() {
        let input = map_text("я", Mods::default(), Some(Code::KeyZ), Some('я'));
        assert_eq!((input.key, input.unshifted), (Vt::Z, 'я'));
    }

    #[test]
    fn shifted_symbols_consume_shift() {
        let input = map_text(
            "!",
            Mods {
                shift: true,
                ..Mods::default()
            },
            Some(Code::Digit1),
            Some('1'),
        );
        assert_eq!((input.key, input.unshifted), (Vt::Digit1, '1'));
        assert_eq!(input.text.as_deref(), Some("!"));
        assert!(input.consumed.contains(VtMods::SHIFT));
    }

    #[test]
    fn option_stays_a_modifier_rather_than_producing_text() {
        let input = map_text(
            "∫",
            Mods {
                alt: true,
                ..Mods::default()
            },
            Some(Code::KeyB),
            Some('b'),
        );
        assert!(input.mods.contains(VtMods::ALT));
        assert!(!input.consumed.contains(VtMods::ALT));
    }

    #[test]
    fn synthetic_text_still_reaches_the_terminal() {
        let input = map_text("é", Mods::default(), None, None);
        assert_eq!(
            (input.key, input.text.as_deref()),
            (Vt::Unidentified, Some("é"))
        );
    }

    #[test]
    fn tab_and_escape_are_named() {
        let named = |key| {
            map_key(
                &KeyEvent {
                    key,
                    mods: Mods::default(),
                },
                None,
                None,
            )
            .map(|input| input.key)
        };
        assert_eq!(named(Key::Tab), Some(Vt::Tab));
        assert_eq!(named(Key::Escape), Some(Vt::Escape));
    }

    fn command_key(key: Key, shift: bool) -> KeyInput {
        let mods = Mods {
            cmd: true,
            logo: true,
            shift,
            ..Mods::default()
        };
        map_key(&KeyEvent { key, mods }, Some(Code::KeyK), Some('k')).unwrap()
    }

    #[test]
    fn a_command_chord_reaches_the_terminal_with_super_and_no_text() {
        let input = command_key(Key::Command('k'), false);
        assert_eq!((input.key, input.text, input.unshifted), (Vt::K, None, 'k'));
        assert!(input.mods.contains(VtMods::SUPER));
    }

    #[test]
    fn command_space_carries_no_text() {
        assert_eq!(command_key(Key::Text(" ".into()), false).text, None);
    }

    #[test]
    fn a_shifted_command_chord_keeps_shift_as_a_modifier() {
        let input = command_key(Key::Command('K'), true);
        assert!(input.mods.contains(VtMods::SUPER | VtMods::SHIFT));
    }

    fn line_editing_text(key: Key, mods: Mods, platform: KeyPlatform) -> Option<String> {
        line_editing(&KeyEvent { key, mods }, platform)?.text
    }

    #[test]
    fn command_chords_edit_the_line_like_ghostty_on_macos() {
        let cmd = Mods {
            cmd: true,
            logo: true,
            ..Mods::default()
        };
        let alt = Mods {
            alt: true,
            ..Mods::default()
        };
        let mac = |key, mods| line_editing_text(key, mods, KeyPlatform::Mac);
        assert_eq!(mac(Key::Backspace, cmd).as_deref(), Some("\x15"));
        assert_eq!(mac(Key::Left, cmd).as_deref(), Some("\x01"));
        assert_eq!(mac(Key::Right, cmd).as_deref(), Some("\x05"));
        assert_eq!(mac(Key::Left, alt).as_deref(), Some("\x1bb"));
        assert_eq!(mac(Key::Right, alt).as_deref(), Some("\x1bf"));
        assert_eq!(mac(Key::Left, Mods::default()), None);
        assert_eq!(line_editing_text(Key::Left, alt, KeyPlatform::Linux), None);
    }

    #[test]
    fn map_key_edits_the_line_as_this_platform_does() {
        let event = KeyEvent {
            key: Key::Backspace,
            mods: crate::test_support::command(),
        };
        if let Some(expected) = line_editing(&event, KeyPlatform::current()) {
            assert_eq!(map_key(&event, Some(Code::Backspace), None), Some(expected));
        }
    }

    #[test]
    fn lock_keys_leave_typing_and_line_editing_alone() {
        let locks = VtMods::CAPS_LOCK | VtMods::NUM_LOCK;
        let left = KeyEvent {
            key: Key::Left,
            mods: Mods {
                alt: true,
                ..Mods::default()
            },
        };
        let typed = map_text("A", Mods::default(), Some(Code::KeyA), Some('a'));
        let edited = line_editing(&left, KeyPlatform::Mac).unwrap();
        for modes in ["", "\x1b[>1u"] {
            let mut terminal = new_terminal(20, 5).unwrap();
            terminal.vt_write(modes.as_bytes());
            for (input, bytes) in [(&typed, &b"A"[..]), (&edited, b"\x1bb")] {
                let input = KeyInput {
                    mods: input.mods | locks,
                    ..input.clone()
                };
                let sent = TerminalInput::new().unwrap().key(&mut terminal, input);
                assert_eq!(sent.unwrap(), bytes, "{modes:?}");
            }
        }
    }

    #[test]
    fn option_b_is_escape_b() {
        let mut terminal = new_terminal(20, 5).unwrap();
        let option = Mods {
            alt: true,
            ..Mods::default()
        };
        // Option+B types "∫" on a Mac; Alt+B types "b" elsewhere.
        let text = if KeyPlatform::current() == KeyPlatform::Mac {
            "∫"
        } else {
            "b"
        };
        let typed = map_text(text, option, Some(Code::KeyB), Some('b'));
        assert_eq!(
            TerminalInput::new()
                .unwrap()
                .key(&mut terminal, typed)
                .unwrap(),
            b"\x1bb"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn an_option_that_picked_the_character_sends_it_alone() {
        let option = Mods {
            alt: true,
            ..Mods::default()
        };
        let mut input = map_text("∫", option, Some(Code::KeyB), Some('b'));
        input.consumed |= VtMods::ALT;
        for modes in ["", "\x1b[>1u"] {
            let mut terminal = new_terminal(20, 5).unwrap();
            terminal.vt_write(modes.as_bytes());
            let bytes = TerminalInput::new()
                .unwrap()
                .key(&mut terminal, input.clone())
                .unwrap();
            assert_eq!(bytes, "∫".as_bytes(), "{modes:?}");
        }
    }

    #[test]
    fn an_unbound_command_chord_types_nothing_in_legacy_mode() {
        let mut terminal = new_terminal(20, 5).unwrap();
        let bytes = TerminalInput::new()
            .unwrap()
            .key(&mut terminal, command_key(Key::Command('k'), false))
            .unwrap();
        assert_eq!(bytes, b"");
    }

    #[test]
    fn an_unbound_command_chord_reports_super_under_the_kitty_protocol() {
        let mut terminal = new_terminal(20, 5).unwrap();
        terminal.vt_write(b"\x1b[>1u");
        let bytes = TerminalInput::new()
            .unwrap()
            .key(&mut terminal, command_key(Key::Command('k'), false))
            .unwrap();
        assert_eq!(bytes, b"\x1b[107;9u");
    }

    fn spawn_shell() -> Session {
        use std::path::Path;
        use std::sync::Arc;
        use std::time::Duration;
        let session = Session::spawn(
            None,
            Path::new("/tmp"),
            &crate::state::default_config(),
            true,
            Arc::new(|| {}),
        )
        .unwrap();
        type_line(&session, "printf 'benches-%s\\n' ready");
        benches_core::test_support::wait_until(
            Duration::from_secs(15),
            || format!("the shell never prompted: {:#?}", session.grid().lines()),
            || {
                let lines = session.grid().lines();
                let ready = lines
                    .iter()
                    .rposition(|line| line.trim_end().ends_with("benches-ready"))?;
                lines[ready + 1..]
                    .iter()
                    .any(|line| !line.trim().is_empty())
                    .then_some(())
            },
        );
        session
    }

    fn type_line(session: &Session, line: &str) {
        for character in line.chars() {
            session.key(map_text(
                &character.to_string(),
                Mods::default(),
                None,
                None,
            ));
        }
        session.key(
            map_key(
                &KeyEvent {
                    key: Key::Enter,
                    mods: Mods::default(),
                },
                None,
                None,
            )
            .unwrap(),
        );
    }

    fn wait_for_line(session: &Session, want: &str) {
        benches_core::test_support::wait_until(
            std::time::Duration::from_secs(15),
            || format!("{want} never arrived: {:#?}", session.grid().lines()),
            || {
                let lines = session.grid().lines();
                lines
                    .iter()
                    .any(|line| line.trim_end() == want)
                    .then_some(())
            },
        );
    }

    #[test]
    fn ctrl_c_interrupts_the_foreground_process() {
        use std::time::{Duration, Instant};
        let session = spawn_shell();
        let sleep = format!("sleep 4343.{}", std::process::id());
        type_line(&session, &format!("echo started; {sleep} && echo slept"));
        wait_for_line(&session, "started");
        benches_core::test_support::wait_until(
            Duration::from_secs(15),
            || "never busy".to_owned(),
            || session.busy().then_some(()),
        );
        let ctrl_c = map_text(
            "c",
            Mods {
                ctrl: true,
                ..Mods::default()
            },
            Some(Code::KeyC),
            Some('c'),
        );
        let sleeping = || {
            std::process::Command::new("pgrep")
                .args(["-fx", &sleep])
                .output()
                .map(|output| !output.stdout.is_empty())
                .unwrap()
        };
        // `sleep` holds the terminal before it resets its signal handling, so an early ^C is lost.
        // Resend only after the previous one has had time to take effect.
        benches_core::test_support::wait_until(
            Duration::from_secs(15),
            || "sleep was never interrupted".to_owned(),
            || {
                if !sleeping() {
                    return Some(());
                }
                session.key(ctrl_c.clone());
                let settled = Instant::now() + Duration::from_secs(1);
                while sleeping() && Instant::now() < settled {
                    std::thread::sleep(Duration::from_millis(20));
                }
                None
            },
        );
        benches_core::test_support::wait_until(
            Duration::from_secs(15),
            || "never idle".to_owned(),
            || (!session.busy()).then_some(()),
        );
        type_line(&session, "echo after-4");
        wait_for_line(&session, "after-4");
        assert!(
            !session
                .grid()
                .lines()
                .iter()
                .any(|line| line.trim_end() == "slept")
        );
    }

    #[test]
    fn command_backspace_clears_the_line() {
        let session = spawn_shell();
        session.key(map_text("echo stale", Mods::default(), None, None));
        let cmd = Mods {
            cmd: true,
            logo: true,
            ..Mods::default()
        };
        session.key(
            line_editing(
                &KeyEvent {
                    key: Key::Backspace,
                    mods: cmd,
                },
                KeyPlatform::Mac,
            )
            .unwrap(),
        );
        type_line(&session, "echo fresh-7");
        wait_for_line(&session, "fresh-7");
        assert!(
            !session
                .grid()
                .lines()
                .iter()
                .any(|line| line.contains("stale"))
        );
    }
}
