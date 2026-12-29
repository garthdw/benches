use std::path::PathBuf;
use std::process::ExitStatus;

use libghostty_vt::key;

use crate::clipboard::{ClipboardAnswer, ClipboardReadError, ClipboardRequest};
use crate::config::TerminalSettings;
use crate::grid::Surface;
use crate::terminal_input::{KeyInput, PointerInput, PointerPhase, WheelInput};

pub enum Msg {
    Key(KeyInput),
    Focus(bool),
    Pointer(PointerInput),
    Wheel(WheelInput),
    Scrollbar {
        phase: PointerPhase,
        y: f32,
    },
    ScrollbarHover(bool),
    Modifiers(key::Mods),
    Copy,
    Scroll(Scroll),
    /// Clear the screen and the scrollback.
    Clear,
    SelectAll,
    SelectLastOutput,
    /// A `Paste` follows once the UI has read the clipboard; keys wait for it.
    ExpectPaste,
    /// Empty when the clipboard held no text.
    Paste {
        text: String,
        allow_unsafe: bool,
    },
    Search(String),
    SearchStep {
        older: bool,
    },
    /// The answer to `Event::ClipboardRead`.
    ClipboardReply {
        read: ClipboardRequest,
        answer: Result<ClipboardAnswer, ClipboardReadError>,
    },
    Resize(Surface),
    Visibility(Visibility),
    Configure(TerminalSettings),
    Stop,
}

/// Where the keyboard scrolls the view. Negative counts go up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scroll {
    /// By prompts that the shell marked.
    Prompts(isize),
    Pages(isize),
    Top,
    Bottom,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProgressKind {
    Normal,
    Error,
    Paused,
    Indeterminate,
}

/// A program's OSC 9;4 progress report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress {
    pub kind: ProgressKind,
    pub percent: u8,
}

/// What a program says it is doing (OSC 7501).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProgramState {
    Idle,
    Working,
    Blocked,
    Done,
    Error,
}

/// Sent from the actor for the UI to pick up in `poll`.
pub enum Event {
    Copied(String),
    /// The pointer finished selecting this text, for Linux's primary selection.
    Selected(String),
    /// A middle click asked for the primary selection.
    PastePrimary,
    /// A right-click the program didn't take, for the terminal menu; `selected` is whether
    /// there is now a selection to copy.
    ContextMenu {
        selected: bool,
    },
    /// A program set the clipboard, or the selection if `primary` (OSC 52 or 5522); `ask` is
    /// whether the user must agree first.
    ClipboardWrite {
        text: String,
        primary: bool,
        ask: bool,
    },
    /// A program wants the clipboard (OSC 52 `?` or 5522); the actor holds its reply until
    /// `Msg::ClipboardReply`.
    ClipboardRead {
        read: ClipboardRequest,
        ask: bool,
    },
    PasteRejected(String),
    /// The program's title (OSC 0 or 2); empty when it clears it.
    Title(String),
    Exited(ExitStatus),
    /// A bell or desktop notification while not shown with keys, once until it next is.
    /// A bell has an empty title and body; OSC 9 has no title.
    Notify {
        title: String,
        body: String,
    },
    /// The program's progress, or `None` once it removes it, lets it go stale or exits.
    Progress(Option<Progress>),
    /// What the program says it is doing, or `None` once that no longer holds.
    ProgramState(Option<ProgramState>),
    /// A command ended, by the shell's OSC 133 D; `failed` is a non-zero exit code.
    CommandFinished {
        failed: bool,
    },
    /// What the pointer over the terminal would do or its shape changed; read `Session::hover`,
    /// `Session::link_preview` and `Session::pointer_shape`.
    Hover,
    /// A click on a link to a file or folder; `preview` when Shift was held too.
    OpenFile {
        path: PathBuf,
        line: Option<u32>,
        preview: bool,
    },
}

/// How much of a session the UI shows, which decides what it publishes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Visibility {
    /// The terminal itself, published every frame.
    Shown,
    /// Only its tab label, so titles still come back.
    Listed,
    /// Nothing; the latest title waits until it is listed or shown.
    Hidden,
}
