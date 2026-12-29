use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use benches_core::grid::Rgb;
use benches_core::terminal_input::mouse;
use rune::color::srgb_decode;
use rune::tok;
use rune::{
    Anim, AnimRate, Beat, Color, Cursor, Cx, Drag, El, Icon, ImePurpose, IntoTextStr, LoopSpec,
    Phase, PointerButton, PointerEvent, PopupItem, PopupMenu, PressActivation, ScrollSpec,
    Sequence, Span, SystemMaterial, Transition, Tx, WheelEvent, WindowBackdrop, col, effect, el,
    icon, row, text,
};

use crate::app::{
    Confirm, State, answer_full_disk_access, open_project, request_close_project,
    request_close_tab, resolve_confirm, run_command, tray_action,
};
use crate::drag::{self, DropAreas, Item, Place, draggable};
use crate::find;
use crate::input::{self, focus_on_press, pointer_phase, send_pointer};
use crate::keymap::{Command, chord_hint};
use crate::palette::{self, open_palette};
use crate::panel;
use crate::render;
use crate::reorder::List;
use crate::split::{Axis, DIVIDER, Layout};
use crate::windows::{
    ReloadToast, move_tab_to_new_window, move_to_main_window, move_to_new_window,
};
use crate::workspace::{Project, Slot, Status, Tab, Workspace};
use benches_core::config::{OptionAsAlt, Side};
use benches_core::grid::Surface;
use benches_core::protocol::{ProgramState, Progress, ProgressKind, Visibility};
use benches_core::session::{Attention, Session};
use benches_core::terminal_input::{Hover, PointerPhase, WheelInput};
use benches_plugin::abbreviate_home;

pub(crate) const TERMINAL_MARK: u32 = 1;
pub(crate) const DRAWER_MARK: u32 = 2;
pub(crate) const OVERLAY_MARK: u32 = 3;
/// A split's first pane, with the rest after it. `TERMINAL_MARK` is then the area they share.
pub(crate) const PANE_MARK: u32 = 4;
const TRAY_BAR_HEIGHT: f32 = 34.0;
/// Fixed, so the drawer's terminal keeps its size while the drawer slides.
pub(crate) const DRAWER_HEIGHT: f32 = 300.0;
const LINK_PREVIEW_INSET: f32 = 6.0;
const GRIP_HEIGHT: f32 = 10.0;
/// Marks the split pane with the keys.
const ACTIVE_BORDER: f32 = 2.0;
/// The share of a pane's height, from its top, where the pointer shows its grip.
const GRIP_AREA: f32 = 0.1;
const OVERLAY_INSET: f32 = 40.0;
const OVERLAY_PADDING: f32 = 6.0;
const OVERLAY_BLUR: f32 = 16.0;
const DOT: f32 = 7.0;
/// Wider than the traffic lights, which sit over the sidebar.
pub(crate) const SIDEBAR_WIDTH: f32 = 200.0;
const SIDEBAR_WIDTHS: (f32, f32) = (140.0, 480.0);
/// How wide the strip along an edge is that resizes what it borders.
const RESIZE_GRIP: f32 = 6.0;
/// The sidebar's top padding too, so the traffic lights clear the first project.
pub(crate) const TAB_STRIP_HEIGHT: f32 = 36.0;
pub(crate) const TAB_MAX_WIDTH: f32 = 220.0;
const CONFIRM_MAX_WIDTH: f32 = 360.0;
const CONFIRM_MAX_NAMES: usize = 6;
/// The collapsed sidebar: narrower than the traffic lights, which sit above its tabs.
pub(crate) const RAIL_WIDTH: f32 = 44.0;
const RAIL_TAB: f32 = 32.0;
const PILL_RADIUS: f32 = 6.0;
static SIDEBAR_ICON: Icon = Icon {
    name: "sidebar",
    view: 24.0,
    body: r#"<rect x="3" y="4.5" width="18" height="15" rx="3" fill="none" stroke="currentColor" stroke-width="1.6"/><path d="M9.5 4.5v15" stroke="currentColor" stroke-width="1.6"/>"#,
};
/// The sidebar icon with its panel filled in, while the sidebar shows.
static SIDEBAR_SHOWN_ICON: Icon = Icon {
    name: "sidebar-shown",
    view: 24.0,
    body: r#"<rect x="3" y="4.5" width="18" height="15" rx="3" fill="none" stroke="currentColor" stroke-width="1.6"/><path d="M9.5 4.5H6a3 3 0 0 0-3 3v9a3 3 0 0 0 3 3h3.5z" fill="currentColor" stroke="currentColor" stroke-width="1.6"/>"#,
};

static LOCK_ICON: Icon = Icon {
    name: "lock",
    view: 24.0,
    body: r#"<rect x="5" y="11" width="14" height="9.5" rx="2" fill="currentColor"/><path d="M8 11V8a4 4 0 0 1 8 0v3" fill="none" stroke="currentColor" stroke-width="1.8"/>"#,
};

static ASTERISK_ICON: Icon = Icon {
    name: "asterisk",
    view: 24.0,
    body: r#"<path d="M12 3v18M3 12h18M5.6 5.6l12.8 12.8M18.4 5.6L5.6 18.4" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"/>"#,
};

fn background_color(background: Rgb) -> Color {
    let [r, g, b] = [background.r, background.g, background.b]
        .map(|channel| srgb_decode(f32::from(channel) / 255.0));
    Color { r, g, b, a: 1.0 }
}

/// Whether the chrome around a terminal `background` is dark.
pub(crate) fn dark_chrome(background: Rgb) -> bool {
    background_color(background).to_oklab()[0] < 0.6
}

/// Rune's colours with the surfaces in the terminal background's hue, so the window reads as one.
pub(crate) fn chrome_theme(background: Rgb) -> tok::Theme {
    let bg = background_color(background);
    let [lightness, green_red, blue_yellow, _] = bg.to_oklab();
    let dark = dark_chrome(background);
    let base = tok::theme(dark);
    let surface = |lightness| Color::from_oklab([lightness, green_red, blue_yellow, 1.0]);
    let (card, indicator) = if dark {
        // The floor keeps surfaces visible on black, where a step in lightness barely shows.
        ((lightness + 0.045).max(0.2), lightness + 0.2)
    } else {
        (lightness - 0.03, lightness - 0.08)
    };
    tok::Theme {
        bg,
        card: surface(card),
        indicator: surface(indicator),
        card_border: base.card_border.alpha(0.1),
        ..base
    }
}

/// Marks failures, and controls that end a program.
pub(crate) fn danger() -> Color {
    rune::color::oklch(0.66, 0.2, 25.0)
}

/// Marks what runs.
pub(crate) fn success() -> Color {
    rune::color::oklch(0.74, 0.17, 150.0)
}

/// Marks what is paused.
pub(crate) fn warning() -> Color {
    rune::color::oklch(0.8, 0.15, 85.0)
}

fn dot(color: Color) -> El {
    el().size(DOT, DOT).radius(DOT / 2.0).fill(color)
}

/// A terminal on screen.
#[derive(Clone, Copy)]
pub(crate) enum Pane {
    /// The active tab, when it isn't split.
    Tab,
    /// The tab running this session, in the shown split.
    Split(u64),
    Drawer,
    Overlay,
}

impl Pane {
    pub(crate) fn session(self, workspace: &Workspace) -> Option<&Session> {
        match self {
            Pane::Tab => workspace.active_session(),
            Pane::Split(session) => workspace.session_by_id(session),
            Pane::Drawer => workspace.drawer_session(),
            Pane::Overlay => workspace.overlay_session(),
        }
    }
}

/// The right padding, where the thumb is drawn, while there is history to scroll.
fn scrollbar_strip(key: &str, pane: Pane) -> El {
    el().key(format!("{key}-scrollbar"))
        .pin(None, Some(0.0), Some(0.0), Some(0.0))
        .w(render::PADDING_POINTS)
        .cursor(Cursor::Default)
        .on_hover_change(move |state: &mut State, hovered, tx: &mut Tx| {
            if let Some(session) = pane.session(&state.workspace) {
                session.hover_scrollbar(hovered);
            }
            tx.live_only();
        })
        .on_drag(move |state: &mut State, drag: &mut Drag, tx: &mut Tx| {
            let phase = pointer_phase(drag.phase);
            focus_on_press(state, pane, phase, tx);
            if let Some(session) = pane.session(&state.workspace) {
                session.drag_scrollbar(phase, drag.y);
            }
        })
}

/// The cursor for a shape a program picked, or an arrow where Rune has none like it.
fn shape_cursor(shape: mouse::Shape) -> Cursor {
    use mouse::Shape;
    match shape {
        Shape::Pointer => Cursor::Pointer,
        Shape::Text | Shape::VerticalText => Cursor::Text,
        Shape::Grab => Cursor::Grab,
        Shape::Grabbing => Cursor::Grabbing,
        Shape::NotAllowed | Shape::NoDrop => Cursor::NotAllowed,
        Shape::Move => Cursor::Move,
        Shape::AllScroll => Cursor::AllScroll,
        Shape::ColResize => Cursor::ResizeColumn,
        Shape::RowResize => Cursor::ResizeRow,
        Shape::EwResize => Cursor::ResizeEw,
        Shape::NsResize => Cursor::ResizeNs,
        Shape::NwseResize | Shape::NwResize | Shape::SeResize => Cursor::ResizeNwse,
        Shape::NeswResize | Shape::NeResize | Shape::SwResize => Cursor::ResizeNesw,
        Shape::NResize => Cursor::ResizeN,
        Shape::EResize => Cursor::ResizeE,
        Shape::SResize => Cursor::ResizeS,
        Shape::WResize => Cursor::ResizeW,
        _ => Cursor::Default,
    }
}

/// A terminal drawn into `mark`, taking pointer input for the session `pane` shows.
/// Pressing it sends keys to it, so the drawer and each tab take focus by click.
fn terminal_surface(mark: u32, key: &str, state: &State, pane: Pane) -> El {
    let session = pane.session(&state.workspace);
    let scrollable = session.is_some_and(|session| session.grid().scrollbar.is_some());
    let hover = session.map_or(Hover::Text, Session::hover);
    let cursor = match hover {
        _ if state.pointer_hidden => Cursor::Hidden,
        Hover::Link => Cursor::Pointer,
        _ if let Some(shape) = session.and_then(Session::pointer_shape) => shape_cursor(shape),
        Hover::Report => Cursor::Default,
        Hover::Text => Cursor::Text,
    };
    let surface = effect(mark)
        .key(key)
        .cursor(cursor)
        .pointer_buttons([PointerButton::Middle])
        // macOS makes Ctrl+click a right click, but a program tracking the mouse expects a
        // left click with Ctrl, as other terminals send.
        .control_click_presses()
        .children(scrollable.then(|| scrollbar_strip(key, pane)))
        .children(session.and_then(|session| link_preview(state, session, key)))
        .on_drag(move |state: &mut State, drag: &mut Drag, tx: &mut Tx| {
            let phase = pointer_phase(drag.phase);
            let button = match tx.button() {
                PointerButton::Middle => mouse::Button::Middle,
                _ => mouse::Button::Left,
            };
            let focuses = focus_on_press(state, pane, phase, tx);
            if focusing_click(tx) {
                return;
            }
            // A modifier released in the same frame as the press already shows in `tx.mods()`.
            let mods = match phase {
                PointerPhase::Press => drag.press_mods(),
                _ => tx.mods(),
            };
            let session = pane.session(&state.workspace);
            send_pointer(session, phase, Some(button), drag.x, drag.y, mods, focuses);
        })
        .on_secondary_press_local(move |state: &mut State, event: PointerEvent, tx: &mut Tx| {
            if focusing_click(tx) {
                return;
            }
            let session = pane.session(&state.workspace);
            // Rune reports the right button once, with no separate release.
            for phase in [PointerPhase::Press, PointerPhase::Release] {
                let button = Some(mouse::Button::Right);
                send_pointer(session, phase, button, event.x, event.y, tx.mods(), false);
            }
            state.pending_menu =
                session.map(|session| (session.id(), (event.window_x, event.window_y)));
        })
        .on_wheel(move |state: &mut State, event: WheelEvent, tx: &mut Tx| {
            if let Some(session) = pane.session(&state.workspace) {
                // Off macOS, Rune turns a Shift+wheel horizontal; a terminal only scrolls.
                let (dx, dy) = match event.unrouted_dy {
                    Some(dy) => (0.0, dy),
                    None => (event.dx, event.dy),
                };
                session.wheel(WheelInput {
                    dx,
                    dy,
                    x: event.x,
                    y: event.y,
                    mods: input::vt_mods(event.mods),
                });
            }
            pointer_used(state, tx);
            true
        });
    // Rune draws a frame for each move a handler takes, and over plain text a move does nothing.
    if hover == Hover::Text && !state.command_held && !state.pointer_hidden {
        return surface;
    }
    surface.on_pointer_move_local(move |state: &mut State, event: PointerEvent, tx: &mut Tx| {
        let session = pane.session(&state.workspace);
        send_pointer(
            session,
            PointerPhase::Move,
            None,
            event.x,
            event.y,
            tx.mods(),
            false,
        );
        pointer_used(state, tx);
    })
}

/// Shows the pointer that typing hid, or else leaves the view as it is.
pub(crate) fn pointer_used(state: &mut State, tx: &mut Tx) {
    if !std::mem::take(&mut state.pointer_hidden) {
        tx.live_only();
    }
}

/// Where the hovered link goes, as a browser shows it: in a bottom corner, or at the top when the
/// pointer is down there.
fn link_preview(state: &State, session: &Session, key: &str) -> Option<El> {
    let preview = session.link_preview()?;
    let theme = chrome_theme(state.theme().background);
    let inset = Some(LINK_PREVIEW_INSET);
    let (top, bottom) = if preview.near_bottom {
        (inset, None)
    } else {
        (None, inset)
    };
    let label = text(preview.label).color(theme.text).truncate();
    Some(
        row()
            .pin(inset, top, inset, bottom)
            .inert()
            // Jumps between links and corners rather than sliding over the text.
            .frame_motion(Anim::INSTANT)
            .child(
                row()
                    .key(format!("{key}-link"))
                    .frame_motion(Anim::INSTANT)
                    .min_w(0.0)
                    .px(8.0)
                    .py(4.0)
                    .radius(6.0)
                    .fill(theme.card)
                    .border(1.0, theme.card_border)
                    .child(label),
            ),
    )
}

/// The press brought the window forward, so it only focuses the window and the pane.
fn focusing_click(tx: &Tx) -> bool {
    tx.press_activation() == Some(PressActivation::Activating)
}

fn status_text(status: &Status) -> &str {
    match status {
        Status::Running => "running",
        Status::Stopped => "stopped",
        Status::Exited => "exited",
        Status::Failed(reason) => reason,
    }
}

fn tray_menu() -> PopupMenu {
    PopupMenu::new()
        .item(PopupItem::new("restart", "Restart"))
        .item(PopupItem::new("stop", "Stop"))
        .item(PopupItem::new("remove", "Remove"))
}

fn button(theme: &tok::Theme, key: String, label: &str, active: bool) -> El {
    row()
        .key(key)
        .role("button")
        .label(label)
        .items_center()
        .gap(6.0)
        .fill(if active {
            theme.control_off
        } else {
            Color::TRANSPARENT
        })
}

/// Lightens a control under the pointer. Overlays, so an active control keeps its fill.
pub(crate) fn reactive(theme: &tok::Theme, control: El) -> El {
    control.hover(theme.control_track).press(theme.control_off)
}

pub(crate) fn pill(
    theme: &tok::Theme,
    key: String,
    label: &str,
    active: bool,
    markers: impl IntoIterator<Item = El>,
) -> El {
    let medium = active.then(|| Span::new(0, label.len()).weight(500.0));
    let spans = medium.into_iter().collect();
    reactive(theme, pill_spans(theme, key, label, active, markers, spans))
}

/// A pill whose label is styled by `spans`.
pub(crate) fn pill_spans(
    theme: &tok::Theme,
    key: String,
    label: &str,
    active: bool,
    markers: impl IntoIterator<Item = El>,
    spans: Vec<Span>,
) -> El {
    button(theme, key, label, active)
        .px(PILL_PADDING)
        .py(4.0)
        .radius(PILL_RADIUS)
        .children(markers)
        .child(
            text(label.to_owned())
                .color(theme.text)
                .spans(spans)
                .truncate(),
        )
}

/// A tooltip naming `command`, with its shortcut.
fn command_help(state: &State, button: El, command: Command) -> El {
    button
        .help(command.label())
        .help_keys(command.hint(&state.config))
}

fn attention_dot(accent: Color, attention: Attention) -> Option<El> {
    match attention {
        Attention::None => None,
        Attention::Alert => Some(dot(accent).key("attention")),
    }
}

/// How long the modifiers are held before the digits show, so that ⌘C doesn't flash them.
const DIGIT_DELAY: f32 = 0.25;
/// How far a digit's badge sticks out of its item: the gap between tabs, so the next can't cover it.
const DIGIT_OVERHANG: f32 = 4.0;

/// The digit that picks item `index` of `list`, as a badge over the item's corner.
fn digit_hint(state: &State, theme: &tok::Theme, list: List, index: usize) -> Option<El> {
    (state.digits_shown == Some(list) && index < 9).then(|| {
        row()
            .key(format!("{}-digit", list.key(index)))
            .pin(None, Some(-DIGIT_OVERHANG), Some(-DIGIT_OVERHANG), None)
            .transition(Transition::opacity())
            .enter_delay(DIGIT_DELAY)
            .child(
                // Opaque, as it covers the item's corner.
                keycap(theme, (index + 1).to_string())
                    .fill(theme.card)
                    .border(1.0, theme.card_border),
            )
    })
}

/// Longer than the digits' delay, as the popup covers more.
const SHORTCUTS_DELAY: f32 = 0.5;
/// About how wide a column gets, to tell how many fit.
const SHORTCUTS_COLUMN_WIDTH: f32 = 260.0;
const SHORTCUTS_ROW_HEIGHT: f32 = 26.0;
const SHORTCUTS_FONT: tok::TextStyle = tok::TextStyle::new(14.0, 500.0);
/// Fills a column this far before starting another.
const SHORTCUTS_MIN_ROWS: usize = 5;
const SHORTCUTS_MAX_COLUMNS: usize = 3;
const SHORTCUTS_INSET: f32 = 12.0;

/// The shortcuts of the modifiers held, in a corner of the window.
fn shortcut_popup(state: &State, cx: &Cx<State>, theme: &tok::Theme) -> Option<El> {
    let hints = &state.shortcut_hints;
    // The command centre shows its rows' own shortcuts.
    if hints.is_empty() || state.palette.open {
        return None;
    }
    let (width, _) = cx.window_size();
    let columns = ((width - 4.0 * SHORTCUTS_INSET) / SHORTCUTS_COLUMN_WIDTH) as usize;
    let columns = columns.clamp(1, SHORTCUTS_MAX_COLUMNS);
    let rows = hints.len().div_ceil(columns).max(SHORTCUTS_MIN_ROWS);
    let line = || row().h(SHORTCUTS_ROW_HEIGHT).items_center();
    let columns = hints.chunks(rows).map(|hints| {
        let chords = hints.iter().map(|hint| {
            line()
                .justify_end()
                .child(keycap_in(theme, SHORTCUTS_FONT, hint.chord.clone()))
        });
        let labels = hints.iter().map(|hint| {
            line().child(
                text(hint.label.clone())
                    .font(SHORTCUTS_FONT)
                    .color(theme.text),
            )
        });
        row()
            .gap(8.0)
            .child(col().children(chords))
            .child(col().children(labels))
    });
    let inset = Some(SHORTCUTS_INSET);
    Some(
        row()
            .key("shortcut-popup")
            .pin(None, None, inset, inset)
            // Links under it stay clickable, as following one holds the same modifier.
            .inert()
            .transition(Transition::opacity())
            .enter_delay(SHORTCUTS_DELAY)
            .padding(SHORTCUTS_INSET)
            .gap(20.0)
            .radius(10.0)
            .fill(theme.card)
            .border(1.0, theme.card_border)
            .shadow(8.0, 24.0, theme.shadow)
            .children(columns),
    )
}

const SCROLL_FADE: f32 = 16.0;
const PILL_PADDING: f32 = 10.0;

/// Keeps `shown` on screen in a scrolling list, also when the list is resized.
fn reveal_shown(list: El, shown: Option<String>) -> El {
    list.scroll_edge_fade(SCROLL_FADE)
        .scroll_margin(SCROLL_FADE)
        .on_layout_tx(move |_: &mut State, _, tx: &mut Tx| {
            if let Some(shown) = &shown {
                tx.scroll_into_view(shown.clone());
            }
            tx.live_only();
        })
}

/// Tabs in a row, which scrolls when they don't fit, with `shown` kept on screen.
pub(crate) fn scrolling_tabs(key: &str, shown: Option<String>, tabs: Vec<El>) -> El {
    let list = row()
        .key(key.to_owned())
        .h_full()
        .shrink()
        .gap(4.0)
        // Room for the last tab's digit, which would be clipped.
        .pr(DIGIT_OVERHANG)
        .items_center()
        .scroll_x()
        .scroll_x_wheel(true);
    reveal_shown(list, shown).children(tabs)
}

/// Dots at the edges of the tab strip, towards tabs whose own attention dot is scrolled out of view.
fn hidden_attention(
    project: &Project,
    cx: &Cx<State>,
    accent: Color,
    areas: &DropAreas,
) -> Vec<El> {
    let Some([left, _, width, _]) = cx.layout("tabs") else {
        return Vec::new();
    };
    let (mut before, mut after) = (false, false);
    for (tab, span) in project.tabs.iter().zip(areas.tabs.iter()) {
        if tab.session.attention() == Attention::Alert {
            let dot_start = span.start + PILL_PADDING;
            before |= dot_start < left;
            after |= dot_start + DOT > left + width;
        }
    }
    let edge = |key: &str, left, right| {
        row()
            .key(key.to_owned())
            .pin(left, Some(0.0), right, Some(0.0))
            .items_center()
            .inert()
            .child(dot(accent))
    };
    let before = before.then(|| edge("tabs-alert-before", Some(0.0), None));
    let after = after.then(|| edge("tabs-alert-after", None, Some(0.0)));
    before.into_iter().chain(after).collect()
}

/// What each list shows as selected, by element, with the session it stands for: selecting another
/// one scrolls to it.
pub(crate) fn shown_items(state: &State) -> Vec<(String, Option<u64>)> {
    let Some(project) = state.workspace.project() else {
        return Vec::new();
    };
    let session = |tab: &Tab| Some(tab.session.id());
    let tab = (project.active_tab()).map(|tab| (List::Tabs.key(project.active_tab), session(tab)));
    let chip = (project.drawer_tab()).map(|tab| (chip_key(project.drawer), session(tab)));
    let panel = project.dock.shown_tab().map(|key| (key, None));
    let project = Some((List::Projects.key(state.workspace.active), None));
    [project, tab, chip, panel].into_iter().flatten().collect()
}

fn chip_key(index: usize) -> String {
    format!("chip-{index}")
}

const PROGRESS_WIDTH: f32 = 28.0;
/// The part of the bar that slides along it while the program can't tell how far it is.
const PROGRESS_SEGMENT_WIDTH: f32 = 10.0;

fn progress_bar(theme: &tok::Theme, accent: Color, tab: &Tab) -> Option<El> {
    let working = (tab.program_state == Some(ProgramState::Working)).then_some(Progress {
        kind: ProgressKind::Indeterminate,
        percent: 0,
    });
    let progress = tab.progress.or(working)?;
    let filled = |color| {
        el().w(PROGRESS_WIDTH * f32::from(progress.percent) / 100.0)
            .fill(color)
    };
    let fill = match progress.kind {
        ProgressKind::Normal => filled(accent),
        ProgressKind::Error => filled(danger()),
        ProgressKind::Paused => filled(warning()),
        ProgressKind::Indeterminate => {
            let past_the_end = PROGRESS_WIDTH / PROGRESS_SEGMENT_WIDTH;
            el().key("progress-segment")
                .w(PROGRESS_SEGMENT_WIDTH)
                .radius(2.0)
                .fill(theme.text_secondary)
                .looping(
                    LoopSpec::slide(1.4, [-1.0, 0.0], [past_the_end, 0.0])
                        .fps(AnimRate::DEFAULT_ICON_FPS),
                )
        }
    };
    Some(
        row()
            .key("progress")
            .w(PROGRESS_WIDTH)
            .h(4.0)
            .radius(2.0)
            .clip_rounded(2.0)
            .fill(rune::color::oklcha(0.5, 0.0, 0.0, 0.3))
            .child(fill.h_full()),
    )
}

const PROGRAM_STATE_SIZE: f32 = 11.0;
/// How long after a change its animation may start. An animation plays whenever its element
/// appears, so without this, showing another project would replay its tabs' old changes.
const STATE_CHANGE: Duration = Duration::from_secs(1);

const POP: &[Beat] = &[
    Beat::new(0.0).scale(0.4).rotate(-1.6),
    Beat::new(0.2).scale(1.4),
    Beat::new(0.4),
];
const SHAKE: &[Beat] = &[
    Beat::new(0.0),
    Beat::new(0.07).translate(-2.5, 0.0),
    Beat::new(0.16).translate(2.5, 0.0),
    Beat::new(0.25).translate(-1.5, 0.0),
    Beat::new(0.34).translate(1.5, 0.0),
    Beat::new(0.42),
];
const FLASH: &[Beat] = &[Beat::new(0.0), Beat::new(0.8).opacity(0.0)];

fn just_changed(tab: &Tab) -> bool {
    tab.state_changed
        .is_some_and(|changed| changed.elapsed() < STATE_CHANGE)
}

fn in_background(tab: &Tab) -> bool {
    tab.session.visibility() != Visibility::Shown
}

/// What the tab's program says it is doing, unless it is working, which `progress_bar` shows.
/// Programs such as Claude Code leave this symbol out of their titles for terminals that take
/// their status.
fn program_state_icon(theme: &tok::Theme, tab: &Tab) -> Option<El> {
    let symbol = |key, color| {
        icon(&ASTERISK_ICON, PROGRAM_STATE_SIZE)
            .key(key)
            .color(color)
    };
    Some(match tab.program_state? {
        ProgramState::Working => return None,
        ProgramState::Idle => symbol("state-idle", theme.text),
        ProgramState::Done => {
            let done = symbol("state-done", theme.text);
            if just_changed(tab) && in_background(tab) {
                done.sequence(Sequence::new(POP).release())
            } else {
                done
            }
        }
        ProgramState::Blocked => symbol("state-blocked", warning()),
        ProgramState::Error => {
            let error = symbol("state-error", danger());
            if just_changed(tab) {
                error.sequence(Sequence::new(SHAKE).release())
            } else {
                error
            }
        }
    })
}

/// Draws the eye to a tab whose program has just finished or failed, behind its label.
fn state_change_backdrop(accent: Color, tab: &Tab) -> Option<El> {
    let light = |key, color: Color| el().key(key).w_full().h_full().fill(color.alpha(0.35));
    let light = match tab.program_state? {
        _ if !just_changed(tab) => return None,
        ProgramState::Done if in_background(tab) => light("done-sweep", accent)
            .looping(LoopSpec::slide(0.7, [-1.0, 0.0], [1.0, 0.0]))
            .loop_times(1),
        ProgramState::Error => light("error-flash", danger()).sequence(Sequence::new(FLASH)),
        _ => return None,
    };
    Some(
        row()
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .clip_rounded(PILL_RADIUS)
            .child(light),
    )
}

/// Longer than any tab's outline, so that Rune, which fits a whole number of periods round a border,
/// draws one dash and scales it to the tab.
const RUNNER_PERIOD: f32 = 1000.0;
/// The runner is dashes of growing length that start together: where they overlap is its bright
/// head, and the longer ones trail off behind it.
const RUNNER_DASHES: u8 = 10;
const RUNNER_DASH_STEP: f32 = 32.0;
const RUNNER_SECONDS: f64 = 1.8;

/// A light that runs round a background tab whose program waits for the user.
fn waiting_border(cx: &Cx<State>, tab: &Tab) -> Option<El> {
    if tab.program_state != Some(ProgramState::Blocked) || !in_background(tab) {
        return None;
    }
    let ring = |alpha| {
        el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .radius(PILL_RADIUS)
            .border(1.5, warning().alpha(alpha))
    };
    if cx.is_reduced_motion() {
        return Some(ring(0.8).key("waiting-border").inert());
    }
    let runner = (1..=RUNNER_DASHES).map(|step| {
        let dash = RUNNER_DASH_STEP * f32::from(step);
        ring(0.2)
            .key(format!("runner-{step}"))
            .border_dash(dash, RUNNER_PERIOD - dash)
            .looping(LoopSpec::dash_phase(RUNNER_SECONDS).fps(AnimRate::DEFAULT_ICON_FPS))
    });
    Some(
        ring(0.25)
            .key("waiting-border")
            .inert()
            // Rune's dashes only march anticlockwise.
            .scale_xy(-1.0, 1.0)
            .children(runner),
    )
}

fn status_dot(theme: &tok::Theme, tab: &Tab) -> El {
    dot(match &tab.status {
        Status::Running if tab.command_failed => danger(),
        Status::Running => success(),
        Status::Failed(_) => danger(),
        Status::Stopped | Status::Exited => theme.text_secondary,
    })
}

/// Whether the sidebar shows as the rail, its width and its side padding.
pub(crate) fn sidebar_metrics(state: &State) -> (bool, f32, f32) {
    let rail = state.sidebar_hidden && state.workspace.projects.len() > 1;
    match (state.sidebar_hidden, rail) {
        (false, _) => (rail, state.sidebar_width, 8.0),
        (true, true) => (rail, RAIL_WIDTH, 6.0),
        (true, false) => (rail, 0.0, 0.0),
    }
}

fn sidebar(
    state: &State,
    cx: &Cx<State>,
    theme: &tok::Theme,
    accent: Color,
    areas: &DropAreas,
) -> El {
    let (rail, sidebar_width, sidebar_padding) = sidebar_metrics(state);
    let projects = state
        .workspace
        .projects
        .iter()
        .enumerate()
        .filter(|_| sidebar_width > 0.0)
        .map(|(index, project)| {
            let key = List::Projects.key(index);
            let menu_key = key.clone();
            let active = index == state.workspace.active;
            let shows_close = active || state.hovered_project == Some(index);
            let project_tab = if rail {
                let mut initials = project.name.chars();
                let initials: String = initials
                    .next()
                    .into_iter()
                    .flat_map(char::to_uppercase)
                    .chain(initials.next())
                    .collect();
                let marker = attention_dot(accent, project.attention())
                    .map(|marker| marker.absolute(RAIL_TAB - DOT - 3.0, 3.0));
                reactive(theme, button(theme, key, &project.name, active))
                    .size(RAIL_TAB, RAIL_TAB)
                    .center()
                    .radius(sidebar_radius(rail))
                    .child(text(initials).color(theme.text))
                    .children(marker)
            } else {
                pill(
                    theme,
                    key,
                    &project.name,
                    active,
                    attention_dot(accent, project.attention()),
                )
                .w_full()
                .children(shows_close.then(|| el().grow(1.0)))
                .children(shows_close.then(|| {
                    reactive(theme, el())
                        .key(format!("project-close-{index}"))
                        .role("button")
                        .label("Close project")
                        .px(4.0)
                        .radius(4.0)
                        .child(text("×").color(theme.text_secondary))
                        .on_press(move |state: &mut State| request_close_project(state, index))
                }))
            };
            let project_tab = project_tab
                .help(&project.name)
                .help_row(abbreviate_home(&project.root))
                .children(digit_hint(state, theme, List::Projects, index))
                .children(
                    drag::drop_highlight(state, cx, Place::Project(index))
                        .map(|highlight| highlight.radius(sidebar_radius(rail))),
                );
            let project_tab =
                List::Projects.place(project_tab, state, theme, index, &areas.projects);
            let item = Item::Project(project.root.clone());
            draggable(project_tab, item, &project.name)
                .on_hover_change(move |state: &mut State, hovered, _: &mut Tx| {
                    if hovered {
                        state.hovered_project = Some(index);
                    } else if state.hovered_project == Some(index) {
                        state.hovered_project = None;
                    }
                })
                .on_press(move |state: &mut State| state.workspace.select_project(index))
                .on_secondary_press(move |state: &mut State, _, tx: &mut Tx| {
                    let to_main = state
                        .is_torn_off()
                        .then(|| PopupItem::new("main", "Move to main window"));
                    let to_new = (state.workspace.projects.len() > 1)
                        .then(|| PopupItem::new("move", "Move to new window"));
                    let items: Vec<_> = to_new.into_iter().chain(to_main).collect();
                    if items.is_empty() {
                        return;
                    }
                    let menu = PopupMenu::new().items(items);
                    let Some(project) = state.workspace.projects.get(index) else {
                        return;
                    };
                    let root = project.root.clone();
                    tx.popup_menu(menu, &menu_key, move |state: &mut State, picked, _| {
                        let Some(index) = state.workspace.project_index(&root) else {
                            return;
                        };
                        if picked == Some("move") {
                            move_to_new_window(state, index, None);
                        } else if picked == Some("main") {
                            move_to_main_window(state, index);
                        }
                    });
                })
        });
    let new_project = (areas.new_project.as_deref())
        .map(|folder| new_project_zone(state, cx, theme, folder, rail));
    let list = col().key("projects").w_full();
    // Only as tall as its projects while the zone shows, so that the zone follows the last one.
    let list = if new_project.is_some() {
        list.shrink()
    } else {
        list.grow(1.0)
    };
    let list = list
        .min_h(0.0)
        .gap(2.0)
        // Inside the list, which would clip the digits that stick out of its items.
        .pt(DIGIT_OVERHANG)
        .px(sidebar_padding)
        .pb(sidebar_padding)
        .scroll(ScrollSpec::default());
    // Stays in the tree so its width springs between expanded, rail and gone.
    col()
        .key("sidebar")
        .w(sidebar_width)
        .h_full()
        .pt(TAB_STRIP_HEIGHT - DIGIT_OVERHANG)
        .clip_rounded(0.0)
        .fill(theme.card.alpha(state.config.background_opacity))
        .child(
            el().key("sidebar-titlebar")
                .absolute(0.0, 0.0)
                .size(sidebar_width, TAB_STRIP_HEIGHT)
                .window_drag(),
        )
        .child(
            reveal_shown(list, Some(List::Projects.key(state.workspace.active))).children(projects),
        )
        .children(new_project.map(|zone| el().w_full().px(sidebar_padding).child(zone)))
        .children((!state.sidebar_hidden).then(|| {
            resize_grip("sidebar-resize", state.sidebar_width, |state, width, dx| {
                state.sidebar_width = clamp_sidebar(width + dx);
            })
            .pin(None, Some(0.0), Some(0.0), Some(0.0))
        }))
}

/// The corners of what the sidebar lists.
fn sidebar_radius(rail: bool) -> f32 {
    if rail { 8.0 } else { PILL_RADIUS }
}

/// Where a dragged tab is dropped to open a project for `folder`.
fn new_project_zone(
    state: &State,
    cx: &Cx<State>,
    theme: &tok::Theme,
    folder: &Path,
    rail: bool,
) -> El {
    let highlight = drag::drop_highlight(state, cx, Place::NewProject);
    let border = if highlight.is_some() {
        cx.accent()
    } else {
        theme.text_secondary
    };
    let radius = sidebar_radius(rail);
    let zone = if rail {
        let zone = col().size(RAIL_TAB, RAIL_TAB).center();
        zone.child(text("+").color(theme.text))
    } else {
        let zone = col().w_full().px(PILL_PADDING).py(8.0).gap(2.0);
        let name = text(Project::name_of(folder)).color(theme.text_secondary);
        let title = text("New project").color(theme.text);
        zone.child(title).child(name.truncate())
    };
    zone.key(drag::NEW_PROJECT)
        .label("New project")
        .radius(radius)
        .border(1.0, border)
        .border_dash(4.0, 3.0)
        .children(highlight.map(|highlight| highlight.radius(radius)))
}

/// A strip along an edge that resizes what it borders, now `width` wide: `resize` takes the
/// width a drag began at and how far right it has gone.
pub(crate) fn resize_grip(key: &str, width: f32, resize: fn(&mut State, f32, f32)) -> El {
    el().key(key.to_owned())
        .w(RESIZE_GRIP)
        .cursor(Cursor::ResizeColumn)
        .on_drag(move |state: &mut State, drag: &mut Drag, tx: &mut Tx| {
            if drag.phase == Phase::Down {
                drag.data = width;
            }
            resize(state, drag.data, drag.dx);
            tx.instant();
        })
}

pub(crate) fn clamp_sidebar(width: f32) -> f32 {
    width.clamp(SIDEBAR_WIDTHS.0, SIDEBAR_WIDTHS.1)
}

fn tab_menu(state: &State, index: usize) -> Option<PopupMenu> {
    let project = state.workspace.project()?;
    let session = project.tabs.get(index)?.session.id();
    let split = (project.split_of(session)).map(|_| PopupItem::new("unsplit", "Remove from split"));
    let to_new =
        (state.workspace.can_move_tab()).then(|| PopupItem::new("move", "Move to new window"));
    let close = PopupItem::new("close", "Close tab");
    Some(PopupMenu::new().items(split.into_iter().chain(to_new).chain([close])))
}

/// The progress bar, or the close button on the tab under the pointer. Every tab keeps the room, so
/// neither changes its width or covers its title.
fn tab_end(theme: &tok::Theme, accent: Color, tab: &Tab, index: usize) -> El {
    let session = tab.session.id();
    row()
        .w(PROGRESS_WIDTH)
        .justify_end()
        .children(progress_bar(theme, accent, tab).map(|bar| {
            row()
                .pin(None, Some(0.0), Some(0.0), Some(0.0))
                .items_center()
                .group_opacity(1.0, 0.0)
                .child(bar)
        }))
        .child(
            reactive(theme, el())
                .key(format!("tab-close-{index}"))
                .role("button")
                .label("Close tab")
                .px(4.0)
                .radius(4.0)
                .group_opacity(0.0, 1.0)
                .child(text("×").color(theme.text_secondary))
                .on_press(move |state: &mut State| request_close_tab(state, session)),
        )
}

fn tab_strip(
    state: &State,
    cx: &Cx<State>,
    theme: &tok::Theme,
    accent: Color,
    areas: &DropAreas,
) -> El {
    let (_, sidebar_width, _) = sidebar_metrics(state);
    let tabs = state.workspace.project().map_or_else(Vec::new, |project| {
        let split = project.shown_split();
        project
            .tabs
            .iter()
            .enumerate()
            .map(|(index, tab)| {
                let session = tab.session.id();
                let active = index == project.active_tab;
                let key = List::Tabs.key(index);
                let label = tab.label();
                let pill = pill(
                    theme,
                    key.clone(),
                    label,
                    active,
                    [
                        state_change_backdrop(accent, tab),
                        // The border round a program that waits already asks for attention.
                        attention_dot(accent, tab.session.attention())
                            .filter(|_| tab.program_state != Some(ProgramState::Blocked)),
                        program_state_icon(theme, tab),
                    ]
                    .into_iter()
                    .flatten(),
                )
                .pr(4.0)
                .hover_group()
                .child(tab_end(theme, accent, tab, index))
                .children(waiting_border(cx, tab))
                .children(digit_hint(state, theme, List::Tabs, index))
                .max_w(TAB_MAX_WIDTH);
                let tab = if !active && split.is_some_and(|split| split.contains(session)) {
                    pill.fill(theme.control_track)
                } else {
                    pill
                };
                let tab = List::Tabs.place(tab, state, theme, index, &areas.tabs);
                draggable(tab, Item::Tab(session), label)
                    .on_press(move |state: &mut State| state.workspace.select_tab(index))
                    .on_middle_press(move |state: &mut State| request_close_tab(state, session))
                    .on_secondary_press(move |state: &mut State, _, tx: &mut Tx| {
                        let Some(menu) = tab_menu(state, index) else {
                            return;
                        };
                        tx.popup_menu(menu, &key, move |state: &mut State, picked, _| {
                            let Some((project, Slot::Tab(index))) = state.workspace.locate(session)
                            else {
                                return;
                            };
                            state.workspace.select_project(project);
                            match picked {
                                Some("close") => request_close_tab(state, session),
                                Some("unsplit") => state.workspace.unsplit_tab(index),
                                Some("move") => move_tab_to_new_window(state, session, None),
                                _ => {}
                            }
                        });
                    })
            })
            .collect()
    });
    let toggle_action = if state.sidebar_hidden {
        "Show sidebar"
    } else {
        "Hide sidebar"
    };
    let sidebar_toggle = reactive(theme, el())
        .key("sidebar-toggle")
        .role("button")
        .label(toggle_action)
        .help(toggle_action)
        .help_keys(Command::ToggleSidebar.hint(&state.config))
        .padding(6.0)
        .radius(6.0)
        .child(
            icon(
                if state.sidebar_hidden {
                    &SIDEBAR_ICON
                } else {
                    &SIDEBAR_SHOWN_ICON
                },
                16.0,
            )
            .color(theme.text_secondary),
        )
        .on_press(|state: &mut State| state.sidebar_hidden = !state.sidebar_hidden);
    let shown = (state.workspace.project()).map(|project| List::Tabs.key(project.active_tab));
    let hidden_attention = (state.workspace.project()).map_or_else(Vec::new, |project| {
        hidden_attention(project, cx, accent, areas)
    });
    let tabs = row()
        .h_full()
        .shrink()
        .child(scrolling_tabs("tabs", shown, tabs))
        .children(hidden_attention);
    let new_tab = state.workspace.project().map(|_| {
        let new_tab = pill(theme, "new-tab".to_owned(), "+", false, None);
        command_help(state, new_tab, Command::NewShell)
            .on_press(|state: &mut State, tx: &mut Tx| run_command(state, Command::NewShell, tx))
    });
    row()
        .key("tab-strip")
        .window_drag()
        .w_full()
        .h(TAB_STRIP_HEIGHT)
        .fill(theme.bg.alpha(state.config.background_opacity))
        .gap(4.0)
        // Clears the traffic lights once the sidebar is narrower than them.
        .pl((cx.titlebar_inset() + 8.0 - sidebar_width).max(8.0))
        .pr(8.0)
        .items_center()
        .child(sidebar_toggle)
        .child(tabs)
        .children(new_tab)
        .children(state.secure_input.enabled.then(|| {
            row().grow(1.0).justify_end().child(
                icon(&LOCK_ICON, 16.0)
                    .label("Secure keyboard entry")
                    .color(theme.text_secondary),
            )
        }))
        .children(drag::drop_highlight(state, cx, Place::Strip))
}

pub(crate) fn keycap(theme: &tok::Theme, hint: impl IntoTextStr) -> El {
    keycap_in(theme, tok::type_::LABEL, hint)
}

fn keycap_in(theme: &tok::Theme, font: tok::TextStyle, hint: impl IntoTextStr) -> El {
    el().px(5.0)
        .py(0.5)
        .radius(4.0)
        .fill(theme.control_track)
        .child(text(hint).font(font).color(theme.text_secondary))
}

/// Asks the newest of the pending confirms, which Enter and Escape answer.
fn confirm_card(state: &State, theme: &tok::Theme) -> Option<El> {
    let index = state.confirms.len().checked_sub(1)?;
    let still_running = || "Still running:".to_owned();
    let confirm = state.confirms.get(index)?;
    let (key, title, detail, action) = match confirm {
        Confirm::Paste { .. } => (
            "paste-confirm",
            "Paste this text?".to_owned(),
            "It could run commands.".to_owned(),
            bar_button(theme, "paste-confirm-yes", "Paste"),
        ),
        Confirm::ClipboardWrite { .. } => (
            "clipboard-write-confirm",
            "Replace your clipboard?".to_owned(),
            "A program wants to write to it.".to_owned(),
            bar_button(theme, "clipboard-write-confirm-yes", "Allow"),
        ),
        Confirm::ClipboardRead { .. } => (
            "clipboard-read-confirm",
            "Share your clipboard?".to_owned(),
            "A program wants to read it.".to_owned(),
            bar_button(theme, "clipboard-read-confirm-yes", "Allow"),
        ),
        Confirm::Close { program, .. } => {
            let name = (state.workspace.focused_tab()).map_or("this", |(_, tab)| tab.label());
            (
                "close-confirm",
                format!("Close {name}?"),
                format!(
                    "{} is still running.",
                    program.as_deref().unwrap_or("A program")
                ),
                danger_button(theme, "close-confirm-yes", "Close"),
            )
        }
        Confirm::Quit { .. } => (
            "quit-confirm",
            "Quit Benches?".to_owned(),
            if state.fleet.has_window_besides(state.window) {
                "This ends the programs in every window. Still running in this one:".to_owned()
            } else {
                still_running()
            },
            danger_button(theme, "quit-confirm-yes", "Quit"),
        ),
        Confirm::CloseProject { root, .. } => {
            let name = state
                .workspace
                .project_index(root)
                .and_then(|index| state.workspace.projects.get(index))
                .map_or("this project", |project| &project.name);
            (
                "close-confirm",
                format!("Close {name}?"),
                still_running(),
                danger_button(theme, "close-confirm-yes", "Close"),
            )
        }
    };
    let names = match confirm {
        Confirm::Quit { running } | Confirm::CloseProject { running, .. } => running.as_slice(),
        _ => &[],
    };
    let unlisted = names.len().saturating_sub(CONFIRM_MAX_NAMES);
    let answer = |button: El, hint: String, confirmed: bool| {
        button
            .child(keycap(theme, hint))
            .on_press(move |state: &mut State, tx: &mut Tx| {
                resolve_confirm(state, index, confirmed, tx);
            })
    };
    let cancel = bar_button(theme, format!("{key}-no"), "Cancel");
    let card = col()
        .key(key)
        .max_w(CONFIRM_MAX_WIDTH)
        .gap(4.0)
        .padding(14.0)
        .radius(10.0)
        .fill(theme.card)
        .border(1.0, theme.card_border)
        .shadow(12.0, 40.0, theme.shadow)
        // Keeps clicks between the buttons from reaching the terminal.
        .on_press(|_: &mut State| {})
        .child(
            text(title)
                .font(tok::type_::TITLE)
                .color(theme.text)
                .truncate(),
        )
        .child(text(detail).color(theme.text_secondary))
        .children(
            (names.iter().take(CONFIRM_MAX_NAMES))
                .map(|name| text(name.clone()).color(theme.text).truncate()),
        )
        .children(
            (unlisted > 0)
                .then(|| text(format!("and {unlisted} more")).color(theme.text_secondary)),
        )
        .child(
            row()
                .pt(8.0)
                .gap(8.0)
                .justify_end()
                .child(answer(cancel, "esc".to_owned(), false))
                .child(answer(action, chord_hint("enter"), true)),
        );
    Some(
        col()
            .key("confirm-layer")
            .pin(Some(12.0), Some(12.0), Some(12.0), None)
            .items_center()
            .child(card),
    )
}

fn bar_button(theme: &tok::Theme, key: impl Into<String>, label: &'static str) -> El {
    filled_button(theme, key, label, theme.bg, theme.text)
}

/// A button that ends a program.
fn danger_button(theme: &tok::Theme, key: impl Into<String>, label: &'static str) -> El {
    filled_button(theme, key, label, danger().alpha(0.15), danger())
}

fn filled_button(
    theme: &tok::Theme,
    key: impl Into<String>,
    label: &'static str,
    fill: Color,
    color: Color,
) -> El {
    reactive(theme, row())
        .key(key.into())
        .role("button")
        .label(label)
        .items_center()
        .gap(6.0)
        .px(10.0)
        .py(4.0)
        .radius(6.0)
        .fill(fill)
        .child(text(label).color(color))
}

/// A notice along the top of the window. Only its buttons answer it, so nothing typed can.
fn banner(theme: &tok::Theme, key: &'static str, title: &str, detail: El, buttons: Vec<El>) -> El {
    row()
        .key(key)
        .gap(8.0)
        .items_start()
        .px(10.0)
        .py(6.0)
        .radius(6.0)
        .fill(theme.card)
        // Rune's orange accent, whatever accent the system uses.
        .border(1.0, tok::accent(3, true))
        .child(
            col()
                .gap(4.0)
                .grow(1.0)
                .min_w(0.0)
                .child(text(title.to_owned()).color(theme.text))
                .child(detail),
        )
        .children(buttons)
}

/// A banner showing `error`, if there is one, which Dismiss clears with `dismiss`.
fn error_banner(
    theme: &tok::Theme,
    key: &'static str,
    title: &str,
    error: Option<&str>,
    dismiss: fn(&mut State),
) -> Option<El> {
    let error = error?;
    // TOML errors point at the column with a caret, which needs even widths.
    let detail = text(error.trim_end().to_owned())
        .font(tok::type_::BODY.family(tok::Family::SystemMono))
        .color(theme.text_secondary)
        .wrap();
    let dismiss = bar_button(theme, format!("{key}-dismiss"), "Dismiss").on_press(dismiss);
    Some(banner(theme, key, title, detail, vec![dismiss]))
}

fn full_disk_access_banner(state: &State, theme: &tok::Theme) -> Option<El> {
    state.full_disk_access.as_ref()?;
    let detail = text(
        "Programs started here share Benches' privacy permissions, so without Full Disk Access \
         some can't read even their own data, such as a browser its profiles."
            .to_owned(),
    )
    .color(theme.text_secondary)
    .wrap();
    let open = bar_button(theme, "full-disk-access-open", "Open Settings")
        .on_press(|state: &mut State| answer_full_disk_access(state, true));
    let dismiss = bar_button(theme, "full-disk-access-dismiss", "Dismiss")
        .on_press(|state: &mut State| answer_full_disk_access(state, false));
    Some(banner(
        theme,
        "full-disk-access",
        "Benches doesn't have Full Disk Access",
        detail,
        vec![open, dismiss],
    ))
}

/// The caret, composition and confirmations belong to whichever terminal takes keys.
fn focus_overlays(state: &State, theme: &tok::Theme) -> Vec<El> {
    let mut overlays = Vec::new();
    // While the dock has the keys, text must not be composed into the terminal.
    if !state.dock_focused
        && let Some([width, height]) = state.caret_size
    {
        overlays.push(
            el().key("caret")
                .absolute(0.0, 0.0)
                .live_offset(&state.caret)
                .size(width, height)
                .ime_cursor()
                // Lets Wayland virtual keyboards drop accent popups that would block key repeat.
                .ime_purpose(ImePurpose::Terminal)
                .ime_option_as_alt_mode(match state.config.option_as_alt {
                    OptionAsAlt::Both(alt) => alt.into(),
                    OptionAsAlt::One(Side::Left) => rune::OptionAsAlt::Left,
                    OptionAsAlt::One(Side::Right) => rune::OptionAsAlt::Right,
                }),
        );
        if !state.preedit.is_empty() {
            overlays.push(
                el().key("preedit")
                    .absolute(0.0, 0.0)
                    .live_offset(&state.caret)
                    .fill(theme.bg)
                    .child(text(state.preedit.clone()).color(theme.text)),
            );
        }
    }
    overlays.extend(find::view(state, theme));
    if let Some((_, tab)) = state.workspace.focused_tab()
        && tab.status != Status::Running
    {
        overlays.push(
            row()
                .key("restart-hint")
                .absolute(12.0, 12.0)
                .px(10.0)
                .py(6.0)
                .radius(6.0)
                .fill(theme.card)
                .child(
                    text(format!("{} · Enter restarts", status_text(&tab.status)))
                        .color(theme.text),
                ),
        );
    }
    overlays.extend(confirm_card(state, theme));
    overlays
}

fn tray_bar(
    state: &State,
    project: &Project,
    theme: &tok::Theme,
    accent: Color,
    opacity: f32,
) -> Option<El> {
    (!project.tray.is_empty()).then(|| {
        let chips = project.tray.iter().enumerate().map(|(index, tab)| {
            let key = chip_key(index);
            let open = project.drawer_shows(index);
            let session = tab.session.id();
            pill(
                theme,
                key.clone(),
                tab.label(),
                open,
                [
                    state_change_backdrop(accent, tab),
                    Some(status_dot(theme, tab)),
                    program_state_icon(theme, tab),
                ]
                .into_iter()
                .flatten(),
            )
            .children(progress_bar(theme, accent, tab))
            .max_w(TAB_MAX_WIDTH)
            .on_press(move |state: &mut State| state.workspace.toggle_drawer(index))
            .on_secondary_press(move |_: &mut State, _, tx: &mut Tx| {
                tx.popup_menu(tray_menu(), &key, move |state: &mut State, picked, _| {
                    let index = (state.workspace.project()).and_then(|project| {
                        (project.tray.iter()).position(|tab| tab.session.id() == session)
                    });
                    if let Some(index) = index {
                        tray_action(state, index, picked);
                    }
                });
            })
        });
        let shown = project.drawer_tab().map(|_| chip_key(project.drawer));
        row()
            .key("tray-bar")
            .w_full()
            .h(TRAY_BAR_HEIGHT)
            .gap(4.0)
            .px(8.0)
            .items_center()
            .fill(theme.card.alpha(opacity))
            .child(scrolling_tabs("tray", shown, chips.collect()))
            .child(
                command_help(
                    state,
                    pill(theme, "tray-new".to_owned(), "+", false, None),
                    Command::Palette,
                )
                .on_press(|state: &mut State, tx: &mut Tx| open_palette(state, tx)),
            )
    })
}

/// Stays in the tree with the last tray process it showed, so it can slide out as well as in.
fn drawer(
    state: &State,
    theme: &tok::Theme,
    project: &Project,
    has_tray_bar: bool,
    overlays: Vec<El>,
) -> El {
    let open = project.drawer_tab().is_some();
    let header = project.tray.get(project.drawer).map(|tab| {
        let index = project.drawer;
        let action = |button: El, picked: &'static str| {
            button.on_press(move |state: &mut State| tray_action(state, index, Some(picked)))
        };
        let stop = if tab.status == Status::Running {
            danger_button
        } else {
            bar_button
        };
        row()
            .w_full()
            .h(TRAY_BAR_HEIGHT)
            .gap(8.0)
            .px(8.0)
            .items_center()
            .child(status_dot(theme, tab))
            .child(text(tab.label().to_owned()).color(theme.text).truncate())
            .child(text(status_text(&tab.status).to_owned()).color(theme.text_secondary))
            .child(el().grow(1.0))
            .child(action(
                bar_button(theme, "drawer-restart", "Restart"),
                "restart",
            ))
            .child(action(stop(theme, "drawer-stop", "Stop"), "stop"))
            .child(
                bar_button(theme, "drawer-close", "Close")
                    .on_press(move |state: &mut State| state.workspace.toggle_drawer(index)),
            )
    });
    col()
        .key("drawer")
        .pin(
            Some(0.0),
            None,
            Some(0.0),
            Some(if has_tray_bar { TRAY_BAR_HEIGHT } else { 0.0 }),
        )
        .h(if open { DRAWER_HEIGHT } else { 0.0 })
        .justify_end()
        .clip_rounded(0.0)
        .child(
            col()
                .key("drawer-panel")
                .w_full()
                .h(DRAWER_HEIGHT)
                .fill(theme.card)
                .border(1.0, theme.card_border)
                .children(header)
                .child(
                    terminal_surface(DRAWER_MARK, "drawer-terminal", state, Pane::Drawer)
                        .w_full()
                        .grow(1.0)
                        .min_h(0.0)
                        .children(overlays),
                ),
        )
}

/// The overlay panel's left, top, right and bottom insets in its layer, which leave its terminal
/// whole cells, so the padding is even.
fn overlay_insets(state: &State, cx: &Cx<State>) -> [f32; 4] {
    let layer = cx.layout_size("overlay-layer");
    let (Some([width, height]), Some(metrics)) = (layer, state.metrics) else {
        return [OVERLAY_INSET; 4];
    };
    let pixels = |extent: f32| (extent - 2.0 * (OVERLAY_INSET + OVERLAY_PADDING)) * metrics.scale;
    let (across, down) = Surface::leftover((pixels(width), pixels(height)), metrics);
    let near = |leftover: f32| (leftover / 2.0).floor();
    [
        near(across),
        near(down),
        across - near(across),
        down - near(down),
    ]
    .map(|pixels| OVERLAY_INSET + pixels / metrics.scale)
}

/// The dimming layer and the panel over it, as siblings: inside the layer, the panel's blur
/// would see only what the layer had drawn until the layer's fade in ended.
fn overlay_layer(state: &State, cx: &Cx<State>, theme: &tok::Theme, overlays: Vec<El>) -> [El; 2] {
    let config = &state.config;
    let (fill, blur) = if config.overlay_translucent() {
        (theme.bg.alpha(config.overlay_opacity), OVERLAY_BLUR)
    } else {
        (theme.card, 0.0)
    };
    let layer = el()
        .key("overlay-layer")
        .pin(Some(0.0), Some(TAB_STRIP_HEIGHT), Some(0.0), Some(0.0))
        .fill(theme.shadow_soft)
        .on_press(|state: &mut State| state.workspace.hide_overlay());
    let [left, top, right, bottom] = overlay_insets(state, cx);
    let panel = col()
        .key("overlay-panel")
        .pin(
            Some(left),
            Some(TAB_STRIP_HEIGHT + top),
            Some(right),
            Some(bottom),
        )
        .padding(OVERLAY_PADDING)
        .radius(10.0)
        .clip_rounded(10.0)
        .fill(fill)
        .backdrop_blur(blur)
        .border(1.0, theme.card_border)
        .shadow(12.0, 40.0, theme.shadow)
        // Keeps clicks inside the panel from reaching the layer, which hides it.
        .on_press(|_: &mut State| {})
        .child(
            terminal_surface(OVERLAY_MARK, "overlay-terminal", state, Pane::Overlay)
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .children(overlays),
        );
    [layer, panel]
}

pub(crate) fn pane_key(session: u64) -> String {
    format!("pane-{session}")
}

/// Builds a split's panes and the dividers between them, counting both as it goes.
struct SplitView<'a> {
    state: &'a State,
    cx: &'a Cx<State>,
    theme: &'a tok::Theme,
    panes: u32,
    dividers: usize,
    /// What goes over the pane with the keys.
    overlays: Vec<El>,
}

impl SplitView<'_> {
    fn build(&mut self, layout: &Layout<u64>) -> El {
        let (axis, share, first, second) = match layout {
            Layout::Pane(session) => return self.pane(*session),
            Layout::Split {
                axis,
                share,
                first,
                second,
            } => (*axis, *share, first, second),
        };
        let index = self.dividers;
        self.dividers += 1;
        let key = format!("split-{index}");
        let area = self.cx.layout(&key);
        let side = |child: El, share: f32| match axis {
            Axis::Row => row().w(0.0).min_w(0.0).h_full().grow(share).child(child),
            Axis::Column => col().h(0.0).min_h(0.0).w_full().grow(share).child(child),
        };
        let first = side(self.build(first), share);
        let second = side(self.build(second), 1.0 - share);
        let (split, divider, line, cursor) = match axis {
            Axis::Row => (
                row(),
                row().w(DIVIDER).h_full(),
                el().w(1.0).h_full(),
                Cursor::ResizeColumn,
            ),
            Axis::Column => (
                col(),
                col().h(DIVIDER).w_full(),
                el().h(1.0).w_full(),
                Cursor::ResizeRow,
            ),
        };
        let divider = divider
            .key(format!("divider-{index}"))
            .center()
            .fill(self.theme.bg.alpha(self.state.config.background_opacity))
            .cursor(cursor)
            .child(line.fill(self.theme.indicator))
            .on_drag(move |state: &mut State, drag: &mut Drag, tx: &mut Tx| {
                let (Some([left, top, width, height]), Phase::Move) = (area, drag.phase) else {
                    return;
                };
                let [x, y] = drag.window_point();
                let share = match axis {
                    Axis::Row => (x - left) / width,
                    Axis::Column => (y - top) / height,
                };
                state.workspace.set_split_share(index, share);
                tx.instant();
            });
        split
            .key(key)
            .w_full()
            .h_full()
            .child(first)
            .child(divider)
            .child(second)
    }

    fn pane(&mut self, session: u64) -> El {
        let mark = PANE_MARK + self.panes;
        self.panes += 1;
        let active = self.state.workspace.active_session().map(Session::id) == Some(session);
        let overlays = if active {
            std::mem::take(&mut self.overlays)
        } else {
            Vec::new()
        };
        let border = el()
            .key("active-border")
            .pin(Some(0.0), Some(0.0), Some(0.0), None)
            .h(ACTIVE_BORDER)
            .fill(self.cx.accent());
        let key = pane_key(session);
        terminal_surface(mark, &key, self.state, Pane::Split(session))
            .w_full()
            .h_full()
            .children(active.then_some(border))
            .children(split_highlight(self.state, self.cx, session, &key))
            .children(self.grip(session))
            .children(overlays)
    }

    /// Holds the pane's tab for a drag, as its pill in the strip does, while the pointer is near
    /// the pane's top. It sits in the padding above the text.
    fn grip(&self, session: u64) -> Option<El> {
        let project = self.state.workspace.project()?;
        let tab = project.tabs.get(project.position(session)?)?;
        let bar = el()
            .size(24.0, 3.0)
            .radius(1.5)
            .fill(self.theme.text_secondary.alpha(0.6));
        let grip = reactive(self.theme, row())
            .key(format!("grip-{session}"))
            .role("button")
            .label("Move tab")
            .size(48.0, GRIP_HEIGHT)
            .radius(GRIP_HEIGHT / 2.0)
            .center()
            .cursor(Cursor::Grab)
            .child(bar)
            .on_press(move |state: &mut State| state.workspace.reveal(session));
        let grip = draggable(grip, Item::Pane(session), tab.label());
        let shown = self.state.grip_shown == Some(session);
        let near_top = row()
            .key(format!("grip-area-{session}"))
            .pin(Some(0.0), Some(0.0), Some(0.0), None)
            .h_frac(GRIP_AREA)
            .items_start()
            .justify_center()
            // Not a hit target, so the terminal under it keeps its presses and selection.
            .on_hover_change(move |state: &mut State, inside, _: &mut Tx| {
                if inside {
                    state.grip_shown = Some(session);
                } else if state.grip_shown == Some(session) {
                    state.grip_shown = None;
                }
            })
            .children(shown.then_some(grip));
        Some(near_top)
    }
}

/// Covers the half of the terminal keyed `key` that the dragged tab would take.
fn split_highlight(state: &State, cx: &Cx<State>, session: u64, key: &str) -> Option<El> {
    let Some(Place::Split(pane, edge)) = state.drop_place else {
        return None;
    };
    if pane != session {
        return None;
    }
    let [left, top, width, height] = edge.half(cx.layout_size(key)?);
    Some(
        el().key("drop-highlight")
            .absolute(left, top)
            .size(width, height)
            .fill(cx.accent().alpha(0.2)),
    )
}

/// The active tab's terminal, or those of the split it is in, under `overlays`. Those in
/// `focused` go over the terminal with the keys.
fn terminal_area(
    state: &State,
    cx: &Cx<State>,
    theme: &tok::Theme,
    focused: Vec<El>,
    overlays: Vec<El>,
) -> El {
    let key = "terminal";
    let area = match state.shown_split() {
        Some(split) => {
            let mut view = SplitView {
                state,
                cx,
                theme,
                panes: 0,
                dividers: 0,
                overlays: focused,
            };
            effect(TERMINAL_MARK).key(key).child(
                el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .child(view.build(split)),
            )
        }
        None => {
            let session = state.workspace.active_session().map_or(0, Session::id);
            terminal_surface(TERMINAL_MARK, key, state, Pane::Tab)
                .children(split_highlight(state, cx, session, key))
                .children(focused)
        }
    };
    area.w_full().grow(1.0).min_h(0.0).children(overlays)
}

pub(crate) fn view(state: &State, cx: &mut Cx<State>) -> El {
    let system_dark = cx.system_dark();
    if state.system_dark.replace(system_dark) != system_dark
        && let Some(waker) = &state.waker
    {
        waker();
    }
    let theme = chrome_theme(state.theme().background);
    let accent = cx.accent();
    let areas = Rc::new(DropAreas::new(state, cx, sidebar_metrics(state).1));
    let mut overlays = Vec::new();
    if state.workspace.projects.is_empty() {
        overlays.push(
            col()
                .key("empty-hint")
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .center()
                .child(
                    text(match Command::OpenProject.hint(&state.config) {
                        Some(hint) => format!("Open a folder with {hint}, or drop one here"),
                        None => "Drop a folder here to open it".to_owned(),
                    })
                    .color(theme.text_secondary),
                ),
        );
    }
    let banners: Vec<El> = [
        error_banner(
            &theme,
            "config-error",
            "config.toml not applied",
            state.config_error.as_deref(),
            |state| state.config_error = None,
        ),
        error_banner(
            &theme,
            "plugin-error",
            "Plugins left out",
            state.fleet.plugin_error().as_deref(),
            |state| state.fleet.dismiss_plugin_error(),
        ),
        full_disk_access_banner(state, &theme),
    ]
    .into_iter()
    .flatten()
    .collect();
    if !banners.is_empty() {
        overlays.push(
            col()
                .key("banners")
                .pin(Some(12.0), None, Some(12.0), Some(12.0))
                .gap(8.0)
                .children(banners),
        );
    }
    if matches!(state.reload_toast, ReloadToast::Shown { .. }) {
        overlays.push(
            row()
                .key("config-reloaded")
                .pin(Some(0.0), None, Some(0.0), Some(16.0))
                .justify_center()
                .child(
                    el().px(12.0)
                        .py(6.0)
                        .radius(6.0)
                        .fill(theme.card)
                        .border(1.0, theme.card_border)
                        .child(text("Config reloaded").color(theme.text)),
                ),
        );
    }
    let focus_overlays = focus_overlays(state, &theme);
    let project = state.workspace.project();
    let drawer_focused = project.is_some_and(|project| project.drawer_focused);
    let mut tab_overlays = Vec::new();
    let mut drawer_overlays = Vec::new();
    let mut overlay_overlays = Vec::new();
    if project.is_some_and(|project| project.overlay_open) {
        overlay_overlays = focus_overlays;
    } else if drawer_focused {
        drawer_overlays = focus_overlays;
    } else {
        tab_overlays = focus_overlays;
    }
    let opacity = state.config.background_opacity;
    let tray_bar = project.and_then(|project| tray_bar(state, project, &theme, accent, opacity));
    let drawer =
        project.map(|project| drawer(state, &theme, project, tray_bar.is_some(), drawer_overlays));
    let overlay = project
        .and_then(Project::overlay_tab)
        .map(|_| overlay_layer(state, cx, &theme, overlay_overlays));
    let terminal = col()
        .h_full()
        .grow(1.0)
        .min_w(0.0)
        .child(tab_strip(state, cx, &theme, accent, &areas))
        .child(terminal_area(state, cx, &theme, tab_overlays, overlays))
        .children(tray_bar)
        .children(drawer)
        .children(overlay.into_iter().flatten());
    let palette = palette::view(state, &theme, accent);
    // Each surface fills itself, so a translucent root would stack its alpha under theirs.
    let root = row()
        .key("window")
        .w_full()
        .h_full()
        .fill(if opacity < 1.0 {
            Color::TRANSPARENT
        } else {
            theme.bg
        });
    // Without a native blur, Rune would cover the window with its near-opaque fallback tint.
    let native_blur = (cfg!(target_os = "macos") && !rune::is_headless())
        || cx.window_backdrop_supported(WindowBackdrop::Blur);
    let root = if opacity < 1.0 && state.config.background_blur && native_blur {
        root.system_material(SystemMaterial::Glass)
    } else {
        root
    };
    let root = root
        .child(
            el().key("repaint")
                .absolute(0.0, 0.0)
                .size(0.0, 0.0)
                .live_opacity(&state.repaint.live),
        )
        .on_drop_files(|state: &mut State, paths: &[PathBuf], _: &mut Tx| {
            for path in paths.iter().filter(|path| path.is_dir()) {
                open_project(state, path.clone());
            }
        })
        .child(sidebar(state, cx, &theme, accent, &areas))
        .child(terminal)
        .children(panel::dock(state, cx, &theme))
        .children(shortcut_popup(state, cx, &theme))
        .children(palette);
    drag::drop_target(root, state, cx, &theme, areas)
}

pub(crate) fn window_title(workspace: &Workspace) -> String {
    workspace.project().map_or_else(
        || "Benches".to_owned(),
        |project| format!("{} — Benches", project.name),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scenes::add_scene_tray;
    use crate::test_support::{
        crowded_runtime, press_command, runtime_with, settle, workspace_runtime, workspace_state,
    };
    use rune::{ElementInfo, Runtime};

    fn gray(value: u8) -> tok::Theme {
        chrome_theme(Rgb {
            r: value,
            g: value,
            b: value,
        })
    }

    #[test]
    fn the_chrome_is_light_around_a_light_terminal() {
        let lightness = |color: Color| color.to_oklab()[0];
        assert!(lightness(gray(0x10).text) > 0.9);
        assert!(lightness(gray(0xfa).text) < 0.3);
    }

    #[test]
    fn the_sidebar_stands_out_from_a_black_terminal() {
        let theme = gray(0);
        assert_eq!(theme.bg, Color::BLACK);
        assert!(theme.card.to_oklab()[0] > 0.19);
    }

    fn help_of(runtime: &Runtime<State>, found: impl Fn(&ElementInfo) -> bool) -> Option<String> {
        runtime
            .elements()
            .into_iter()
            .find(found)
            .and_then(|element| element.help)
    }

    fn help_by_key(runtime: &Runtime<State>, key: &str) -> Option<String> {
        help_of(runtime, |element| element.key.as_deref() == Some(key))
    }

    fn help_by_text(runtime: &Runtime<State>, text: &str) -> Option<String> {
        help_of(runtime, |element| element.text.as_deref() == Some(text))
    }

    #[test]
    fn the_strip_buttons_name_their_command_and_shortcut() {
        let mut state = workspace_state();
        add_scene_tray(&mut state);
        let runtime = runtime_with(state);
        for (key, label, command) in [
            ("new-tab", "New shell tab", Command::NewShell),
            ("tray-new", "Command centre", Command::Palette),
        ] {
            assert_help(&runtime, key, label, command);
        }
    }

    fn assert_help(runtime: &Runtime<State>, key: &str, label: &str, command: Command) {
        let help = help_by_key(runtime, key).unwrap_or_default();
        assert!(help.starts_with(label), "{key}: {help:?}");
        assert!(
            help.ends_with(&command.hint(&runtime.state.config).unwrap()),
            "{key}: {help:?}"
        );
    }

    #[test]
    fn the_sidebar_toggle_says_what_a_press_does() {
        let mut runtime = workspace_runtime();
        let toggle = Command::ToggleSidebar;
        assert_help(&runtime, "sidebar-toggle", "Hide sidebar", toggle);
        press_command(&mut runtime, toggle);
        settle(&mut runtime);
        assert_help(&runtime, "sidebar-toggle", "Show sidebar", toggle);
    }

    fn assert_names_projects(runtime: &Runtime<State>) {
        for (index, project) in runtime.state.workspace.projects.iter().enumerate() {
            let help = help_by_key(runtime, &List::Projects.key(index)).unwrap_or_default();
            assert!(help.starts_with(&project.name), "{help:?}");
            assert!(help.ends_with(&abbreviate_home(&project.root)), "{help:?}");
        }
    }

    #[test]
    fn a_project_tab_names_the_project_and_its_folder() {
        let mut runtime = workspace_runtime();
        assert_names_projects(&runtime);
        press_command(&mut runtime, Command::ToggleSidebar);
        settle(&mut runtime);
        assert_names_projects(&runtime);
    }

    #[test]
    fn a_project_name_has_no_tooltip_of_its_own() {
        let long = "a project with a name far too long for the sidebar";
        let mut state = workspace_state();
        state.workspace.projects[1].name = long.to_owned();
        let runtime = runtime_with(state);
        assert_eq!(help_by_text(&runtime, long), None);
    }

    #[test]
    fn progress_of_unknown_length_slides_along_its_bar() {
        let mut state = workspace_state();
        state.workspace.projects[0].tabs[0].progress = Some(Progress {
            kind: ProgressKind::Indeterminate,
            percent: 0,
        });
        let mut runtime = runtime_with(state);
        runtime.frame(0.3);
        let before = drawn(&runtime, "progress-segment");
        runtime.frame(0.3);
        let after = drawn(&runtime, "progress-segment");
        assert!(after[0] > before[0], "{before:?} then {after:?}");
    }

    #[test]
    fn a_tab_shows_what_its_program_says_it_is_doing() {
        let mut runtime = workspace_runtime();
        for (state, shown) in [
            (None, [false, false]),
            (Some(ProgramState::Working), [true, false]),
            (Some(ProgramState::Done), [false, true]),
        ] {
            runtime.update(|app, _| app.workspace.projects[0].tabs[0].program_state = state);
            settle(&mut runtime);
            let drawn =
                ["progress-segment", "state-done"].map(|key| runtime.presented(key).is_some());
            assert_eq!(drawn, shown, "{state:?}");
        }
    }

    #[test]
    fn a_waiting_tab_has_an_asterisk_in_place_of_the_attention_dot() {
        let mut runtime = workspace_runtime();
        for (state, shown) in [
            (Some(ProgramState::Done), [true, false]),
            (Some(ProgramState::Blocked), [false, true]),
        ] {
            runtime.update(|app, _| {
                let tab = &mut app.workspace.projects[0].tabs[1];
                tab.program_state = state;
                tab.session.alert();
            });
            settle(&mut runtime);
            let tab = List::Tabs.key(1);
            let drawn = ["attention", "state-blocked"]
                .map(|key| runtime.presented(&format!("{tab}/{key}")).is_some());
            assert_eq!(drawn, shown, "{state:?}");
        }
    }

    #[test]
    fn a_border_runs_round_a_waiting_tab_only_in_the_background() {
        let mut runtime = workspace_runtime();
        runtime.update(|app, _| {
            for (tab, state) in (app.workspace.projects[0].tabs.iter_mut()).zip([
                ProgramState::Blocked,
                ProgramState::Blocked,
                ProgramState::Done,
            ]) {
                tab.program_state = Some(state);
            }
        });
        settle(&mut runtime);
        let drawn = [0, 1, 2].map(|index| {
            let border = format!("{}/waiting-border", List::Tabs.key(index));
            runtime.presented(&border).is_some()
        });
        assert_eq!(drawn, [false, true, false]);
        let runs = |runtime: &Runtime<State>| runtime.presented("runner-1").is_some();
        assert!(runs(&runtime));
        runtime.set_system_reduced_motion(true);
        settle(&mut runtime);
        assert!(
            !runs(&runtime),
            "the border holds still under Reduce Motion"
        );
        let border = format!("{}/waiting-border", List::Tabs.key(1));
        assert!(runtime.presented(&border).is_some());
    }

    #[test]
    fn only_a_recent_change_animates_and_finishing_only_in_the_background() {
        use std::time::Instant;
        let shown = |state, background: bool, changed: Option<Instant>| {
            let mut runtime = workspace_runtime();
            runtime.update(|app, _| {
                let tab = &mut app.workspace.projects[0].tabs[usize::from(background)];
                tab.program_state = Some(state);
                tab.state_changed = changed;
            });
            runtime.frame(0.1);
            ["done-sweep", "error-flash"].map(|key| runtime.presented(key).is_some())
        };
        let now = Some(Instant::now() + STATE_CHANGE);
        assert_eq!(shown(ProgramState::Done, true, now), [true, false]);
        assert_eq!(shown(ProgramState::Done, false, now), [false, false]);
        assert_eq!(shown(ProgramState::Error, true, now), [false, true]);
        assert_eq!(shown(ProgramState::Error, false, now), [false, true]);
        let old = Instant::now().checked_sub(STATE_CHANGE);
        assert_eq!(shown(ProgramState::Done, true, old), [false, false]);
        assert_eq!(shown(ProgramState::Error, true, old), [false, false]);
    }

    const NARROW: (f32, f32) = (620.0, 300.0);

    fn drawn(runtime: &Runtime<State>, key: &str) -> [f32; 4] {
        runtime.presented(key).unwrap().0
    }

    /// Whether the item is wholly inside the strip that scrolls it.
    fn in_view(runtime: &Runtime<State>, strip: &str, item: &str) -> bool {
        let [left, top, width, height] = drawn(runtime, strip);
        let [x, y, item_width, item_height] = drawn(runtime, item);
        x >= left && x + item_width <= left + width && y >= top && y + item_height <= top + height
    }

    #[test]
    fn a_tab_keeps_room_for_its_progress_bar_and_close_button() {
        for title in ["short", &"far longer than any tab is wide ".repeat(9)] {
            let mut runtime = workspace_runtime();
            runtime.update(|state, _| {
                state.workspace.projects[0].tabs[2].program_title = Some(title.to_owned());
            });
            settle(&mut runtime);
            let idle = drawn(&runtime, "tab-2");
            assert!(idle[2] <= TAB_MAX_WIDTH);

            runtime.update(|state, _| {
                state.workspace.projects[0].tabs[2].progress = Some(Progress {
                    kind: ProgressKind::Normal,
                    percent: 50,
                });
            });
            settle(&mut runtime);
            assert_eq!(drawn(&runtime, "tab-2"), idle);
            for key in ["tab-2/progress", "tab-close-2"] {
                let [x, _, width, _] = drawn(&runtime, key);
                let end = idle[0] + idle[2];
                assert!(x >= end - 4.0 - PROGRESS_WIDTH - 0.5, "{key} starts at {x}");
                assert!(x + width <= end, "{key} ends at {}", x + width);
            }
            assert_eq!(drawn(&runtime, "tab-2/progress")[2], PROGRESS_WIDTH);
        }
    }

    #[test]
    fn a_crowded_strip_keeps_its_buttons_and_the_active_tab_on_screen() {
        let mut runtime = crowded_runtime(NARROW);
        for key in ["sidebar-toggle", "new-tab", "tray-new"] {
            let [x, _, width, _] = drawn(&runtime, key);
            assert!(x + width <= NARROW.0, "{key} ends at {}", x + width);
        }
        assert!(in_view(&runtime, "tabs", "tab-14"));
        assert!(!in_view(&runtime, "tabs", "tab-0"));

        press_command(&mut runtime, Command::NextTab);
        settle(&mut runtime);
        assert!(in_view(&runtime, "tabs", "tab-0"));

        runtime.state.workspace.toggle_drawer(14);
        settle(&mut runtime);
        assert!(in_view(&runtime, "tray", "chip-14"));
    }

    #[test]
    fn narrowing_the_window_keeps_the_active_tab_on_screen() {
        let mut runtime = crowded_runtime((2400.0, 300.0));
        assert!(in_view(&runtime, "tabs", "tab-0") && in_view(&runtime, "tabs", "tab-14"));
        runtime.set_viewport(NARROW, 2.0);
        settle(&mut runtime);
        assert!(in_view(&runtime, "tabs", "tab-14"));
    }

    #[test]
    fn a_wheel_scrolls_a_crowded_strip_and_it_stays_there() {
        let mut runtime = crowded_runtime(NARROW);
        let [x, y, width, height] = drawn(&runtime, "tabs");
        let wheel = WheelEvent::new(0.0, 5000.0).precise(false);
        runtime.wheel_event(wheel.at(x + width / 2.0, y + height / 2.0));
        settle(&mut runtime);
        assert!(in_view(&runtime, "tabs", "tab-0"));
        assert!(!in_view(&runtime, "tabs", "tab-14"));
    }

    #[test]
    fn a_tab_held_at_the_edge_of_a_crowded_strip_scrolls_to_the_far_end() {
        let mut runtime = crowded_runtime(NARROW);
        let dragged = runtime.state.session().map(Session::id);
        let (x, y) = runtime.find("tab-14").unwrap();
        let left = drawn(&runtime, "tabs")[0] + 1.0;
        runtime.pointer_down(x, y);
        runtime.pointer_move(x - 20.0, y);
        runtime.pointer_move(left, y);
        settle(&mut runtime);
        runtime.pointer_up(left, y);
        settle(&mut runtime);
        let first = &runtime.state.workspace.projects[0].tabs[0];
        assert_eq!(Some(first.session.id()), dragged);
        assert!(in_view(&runtime, "tabs", "tab-0"));
    }

    /// Drags one item to the middle of another over several frames, as Rune only knows where an
    /// item was grabbed while its drag is under way.
    fn drag_onto(runtime: &mut Runtime<State>, item: &str, other: &str) {
        let (from, to) = (runtime.find(item).unwrap(), runtime.find(other).unwrap());
        runtime.pointer_down(from.0, from.1);
        for (x, y) in [((from.0 + to.0) / 2.0, (from.1 + to.1) / 2.0), to] {
            runtime.pointer_move(x, y);
            runtime.frame(1.0 / 60.0);
        }
        runtime.pointer_up(to.0, to.1);
        runtime.frame(1.0 / 60.0);
    }

    #[test]
    fn a_tab_dragged_in_a_scrolled_strip_moves_past_the_tab_beside_it_only() {
        let mut runtime = crowded_runtime(NARROW);
        let dragged = runtime.state.session().map(Session::id);
        drag_onto(&mut runtime, "tab-14", "tab-13");
        let beside = &runtime.state.workspace.projects[0].tabs[13];
        assert_eq!(Some(beside.session.id()), dragged);
    }

    #[test]
    fn a_project_dragged_in_a_scrolled_sidebar_moves_past_the_one_beside_it_only() {
        let mut runtime = crowded_runtime(NARROW);
        runtime.state.workspace.select_project(13);
        settle(&mut runtime);
        drag_onto(&mut runtime, "project-13", "project-12");
        let projects = &runtime.state.workspace.projects;
        assert_eq!(projects[12].name, "project-11");
        assert_eq!(projects[13].name, "project-10");
    }

    #[test]
    fn a_dot_at_the_edge_points_to_hidden_tabs_that_want_attention() {
        let mut runtime = crowded_runtime(NARROW);
        let dots = |runtime: &Runtime<State>| {
            ["tabs-alert-before", "tabs-alert-after"].map(|key| runtime.find(key).is_some())
        };
        assert_eq!(dots(&runtime), [true, false]);
        runtime.state.workspace.select_tab(4);
        settle(&mut runtime);
        assert_eq!(dots(&runtime), [false, false], "the tab shows its own");
        runtime.state.workspace.projects[0].tabs[14].session.alert();
        settle(&mut runtime);
        assert_eq!(dots(&runtime), [false, true]);
    }

    #[test]
    fn a_crowded_sidebar_keeps_the_active_project_on_screen() {
        let mut runtime = crowded_runtime(NARROW);
        runtime.state.workspace.select_project(13);
        settle(&mut runtime);
        assert!(in_view(&runtime, "projects", "project-13"));
        runtime.state.workspace.select_project(0);
        settle(&mut runtime);
        assert!(in_view(&runtime, "projects", "project-0"));
    }

    #[test]
    fn the_window_title_names_the_active_project() {
        assert_eq!(window_title(&Workspace::default()), "Benches");
        let mut workspace = workspace_state().workspace;
        assert_eq!(window_title(&workspace), "benches — Benches");
        workspace.select_project(1);
        assert_eq!(window_title(&workspace), "site — Benches");
    }
}
