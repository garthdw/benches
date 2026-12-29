use std::io::Write;
use std::ops::Range;
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Result;
use benches_platform::{Link, LinkModifier};
use benches_plugin::abbreviate_home;
use libghostty_vt::effect::ClipboardMime;
use libghostty_vt::grid_ref::GridRef;
use libghostty_vt::key::{Key as Vt, Mods as VtMods};
use libghostty_vt::mode::Mode;
use libghostty_vt::point::{Coordinate, Point, Space};
use libghostty_vt::screen::{CellSemanticContent, CellWide, RowSemanticPrompt, Screen};
use libghostty_vt::selection::gesture::{
    Autoscroll, AutoscrollTickEvent, Behavior, Behaviors, DragEvent, Geometry, Gesture, PressEvent,
    ReleaseEvent,
};
use libghostty_vt::selection::{Adjustment, Selection};
use libghostty_vt::terminal::ScrollViewport;
use libghostty_vt::{Terminal, fmt, paste};
pub use libghostty_vt::{key, mouse};

use crate::LogErr;
use crate::grid::{Scrollbar, Surface};
use crate::link::{self, Target};
use crate::osc::{Osc, OscScanner};
use crate::pointer_shape::PointerShape;
use crate::prompt_click::{PromptClick, PromptMarks};

const AUTOSCROLL: Duration = Duration::from_millis(50);
const MULTI_CLICK: Duration = Duration::from_millis(500);

#[derive(Clone, Debug, PartialEq)]
pub struct KeyInput {
    pub key: Vt,
    pub mods: VtMods,
    /// The modifiers that only picked the `text`, such as Shift, or an Option that types `å`.
    pub consumed: VtMods,
    pub text: Option<String>,
    pub unshifted: char,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerPhase {
    Press,
    Drag,
    Release,
    Move,
}

/// Positions are in points, relative to the terminal surface.
#[derive(Clone, Copy, Debug)]
pub struct PointerInput {
    pub phase: PointerPhase,
    pub button: Option<mouse::Button>,
    pub x: f32,
    pub y: f32,
    pub mods: key::Mods,
    /// For a press, whether it also gave the terminal the keys, which then leaves the shell's
    /// cursor alone.
    pub focuses: bool,
}

/// Held to hover and open links.
pub const LINK_MODS: key::Mods = match benches_platform::LINK_MODIFIER {
    LinkModifier::Ctrl => key::Mods::CTRL,
    LinkModifier::Super => key::Mods::SUPER,
};

/// What the pointer over the terminal would do, which picks its cursor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum Hover {
    #[default]
    Text,
    /// `LINK_MODS` are held over a link, which a click opens.
    Link,
    /// The program tracks the mouse, so a click reaches it instead of selecting.
    Report,
}

#[derive(Clone, Copy, Debug)]
pub struct WheelInput {
    /// Points, positive moving content right: a scroll to the left.
    pub dx: f32,
    pub dy: f32,
    pub x: f32,
    pub y: f32,
    pub mods: key::Mods,
}

/// Moves whole lines out of `remainder`, keeping the fraction for the next delta.
fn whole_lines(remainder: &mut f32, delta: f32) -> i32 {
    *remainder += delta;
    let lines = remainder.trunc();
    *remainder -= lines;
    lines as i32
}

/// Where the hovered link goes, shown while the pointer is over it.
#[derive(Clone, Debug, PartialEq)]
pub struct LinkPreview {
    pub label: String,
    /// The pointer is on the last rows, which a preview at the bottom would cover.
    pub near_bottom: bool,
}

/// How many rows at the bottom a preview may cover.
const PREVIEW_ROWS: u32 = 2;

/// The viewport cells, `start..end` counted row by row, that something covers.
type Cells = (usize, usize);

/// A link that a click with `LINK_MODS` opens.
struct Clickable {
    cells: Cells,
    label: String,
    target: Target,
}

/// The characters of the wrapped line around a cell.
struct LogicalLine {
    characters: Vec<char>,
    /// The viewport index of each of `characters`.
    indices: Vec<usize>,
    /// Which of `characters` the cell holds.
    column: usize,
}

impl LogicalLine {
    fn cells(&self, span: Range<usize>) -> Option<Cells> {
        let start = *self.indices.get(span.start)?;
        let end = match self.indices.get(span.end) {
            Some(&next) => next,
            None => self.indices.last()? + 1,
        };
        Some((start, end))
    }
}

pub fn open_link(link: Link) {
    thread::spawn(move || benches_platform::open(&link).log_err("open link"));
}

/// False if libghostty refused the text because it could run commands.
pub(crate) fn paste_text(
    terminal: &mut Terminal<'_>,
    text: &str,
    allow_unsafe: bool,
) -> Result<bool> {
    let mimes = [ClipboardMime::new(b"text/plain")];
    let options = paste::Options::new().with_allow_unsafe(allow_unsafe);
    match terminal.paste(options, &mimes, |_, out: &mut dyn Write| {
        out.write_all(text.as_bytes())
    }) {
        Ok(_) => {
            terminal.scroll_viewport(ScrollViewport::Bottom)?;
            Ok(true)
        }
        Err(libghostty_vt::Error::Rejected) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// Whether a press goes to the program. Shift keeps it for the terminal, unless the program asked
/// for Shift too (XTSHIFTESCAPE).
fn reports_presses(terminal: &Terminal<'_>, mods: key::Mods) -> Result<bool> {
    Ok(terminal.is_mouse_tracking()?
        && (!mods.contains(key::Mods::SHIFT) || terminal.mouse_shift_capture()? == Some(true)))
}

/// Ghostty's default `adjust_selection` binds: Shift alone with a cursor key moves the
/// selection's end.
fn selection_adjustment(input: &KeyInput) -> Option<Adjustment> {
    let held =
        input.mods & (key::Mods::SHIFT | key::Mods::CTRL | key::Mods::ALT | key::Mods::SUPER);
    if held != key::Mods::SHIFT {
        return None;
    }
    Some(match input.key {
        Vt::ArrowLeft => Adjustment::Left,
        Vt::ArrowRight => Adjustment::Right,
        Vt::ArrowUp => Adjustment::Up,
        Vt::ArrowDown => Adjustment::Down,
        Vt::PageUp => Adjustment::PageUp,
        Vt::PageDown => Adjustment::PageDown,
        Vt::Home => Adjustment::Home,
        Vt::End => Adjustment::End,
        _ => return None,
    })
}

pub(crate) fn selection_text(terminal: &Terminal<'_>) -> Result<Option<String>> {
    let Some(selection) = terminal.selection()? else {
        return Ok(None);
    };
    let mut formatter = fmt::Formatter::new(terminal)?;
    formatter
        .set_selection(Some(selection))?
        .set_format(fmt::Format::Plain)?
        .set_unwrap(true)?;
    let bytes = formatter.format_alloc(None)?;
    Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
}

/// Turns raw input into terminal bytes or selection changes. Lives with the `Terminal` on its actor.
pub struct TerminalInput {
    key_encoder: key::Encoder<'static>,
    key_event: key::Event<'static>,
    mouse_encoder: mouse::Encoder<'static>,
    mouse_event: mouse::Event<'static>,
    gesture: Gesture<'static>,
    press: PressEvent<'static>,
    drag: DragEvent<'static>,
    release: ReleaseEvent<'static>,
    autoscroll_tick: AutoscrollTickEvent<'static>,
    started: Instant,
    pub(crate) surface: Option<Surface>,
    pub(crate) selecting: bool,
    pressed: Option<mouse::Button>,
    /// When the last selecting press began. A Shift press within `MULTI_CLICK` of it counts
    /// another click, as Ghostty does, rather than extending the selection.
    last_press: Option<Instant>,
    position: (f32, f32),
    pub(crate) next_autoscroll: Option<Instant>,
    wheel_remainder: f32,
    wheel_column_remainder: f32,
    /// How far below the thumb's top the pointer holds it, while dragging the scrollbar.
    pub(crate) scrollbar_grab: Option<f32>,
    /// Set by `select` for the actor to take, as libghostty doesn't mark the render state dirty.
    pub selection_changed: bool,
    hover: Hover,
    /// The configured `selection-word-chars`; unset uses libghostty's default, Ghostty's.
    word_chars: Option<Vec<char>>,
    /// The configured `cursor-click-to-move`.
    pub(crate) click_to_move: bool,
    scanner: OscScanner,
    prompt_marks: PromptMarks,
    shape: PointerShape,
    /// Whether the held press gave the terminal the keys.
    focusing: bool,
    /// The viewport cells, `start..end` counted row by row, of the link `LINK_MODS` hover.
    pub(crate) link: Option<Cells>,
    pub(crate) preview: Option<LinkPreview>,
    /// The folder that file names in the output are relative to.
    pub(crate) directory: Box<dyn Fn() -> Option<PathBuf>>,
}

impl TerminalInput {
    pub fn new() -> Result<Self> {
        crate::grid::enable_png_images();
        let mut press = PressEvent::new()?;
        press.set_repeat_interval(MULTI_CLICK)?;
        Ok(Self {
            key_encoder: key::Encoder::new()?,
            key_event: key::Event::new()?,
            mouse_encoder: mouse::Encoder::new()?,
            mouse_event: mouse::Event::new()?,
            gesture: Gesture::new()?,
            press,
            drag: DragEvent::new()?,
            release: ReleaseEvent::new()?,
            autoscroll_tick: AutoscrollTickEvent::new()?,
            started: Instant::now(),
            surface: None,
            selecting: false,
            pressed: None,
            last_press: None,
            position: (0.0, 0.0),
            next_autoscroll: None,
            wheel_remainder: 0.0,
            wheel_column_remainder: 0.0,
            scrollbar_grab: None,
            selection_changed: false,
            hover: Hover::Text,
            word_chars: None,
            click_to_move: true,
            scanner: OscScanner::default(),
            prompt_marks: PromptMarks::default(),
            shape: PointerShape::default(),
            focusing: false,
            link: None,
            preview: None,
            directory: Box::new(|| None),
        })
    }

    /// Ends any press, drag or selection, whose release would go to whichever session is shown next.
    /// Returns the release report for a button the program saw pressed, so it isn't left held.
    pub(crate) fn cancel_pointer(&mut self, terminal: &Terminal<'_>) -> Result<Vec<u8>> {
        self.selecting = false;
        self.next_autoscroll = None;
        self.scrollbar_grab = None;
        match (self.pressed.take(), self.surface) {
            (Some(button), Some(surface)) => self.report(
                terminal,
                surface,
                mouse::Action::Release,
                Some(button),
                key::Mods::empty(),
            ),
            _ => Ok(Vec::new()),
        }
    }

    fn select(
        &mut self,
        terminal: &Terminal<'_>,
        selection: Option<libghostty_vt::selection::Selection<'_>>,
    ) -> Result<()> {
        terminal.set_selection(selection)?;
        self.selection_changed = true;
        Ok(())
    }

    pub(crate) fn set_word_chars(&mut self, word_chars: &[char]) -> Result<()> {
        self.press.set_word_boundary_codepoints(word_chars)?;
        self.drag.set_word_boundary_codepoints(word_chars)?;
        self.autoscroll_tick
            .set_word_boundary_codepoints(word_chars)?;
        self.word_chars = Some(word_chars.to_vec());
        Ok(())
    }

    /// Ghostty's right click: the word or link under the pointer, unless the selection holds it.
    fn select_under_right_click(
        &mut self,
        terminal: &Terminal<'_>,
        surface: Surface,
        position: Coordinate,
    ) -> Result<()> {
        let point = Point::Viewport(position);
        if let Some(selection) = terminal.selection()?
            && selection.contains(point)?
        {
            return Ok(());
        }
        let selection = match Self::link_selection(terminal, surface, position)? {
            Some(link) => Some(link),
            None => {
                let word = terminal.select_word(terminal.grid_ref(point)?);
                match &self.word_chars {
                    Some(word_chars) => word.with_boundary_codepoints(word_chars),
                    None => word,
                }
                .finish()?
            }
        };
        if selection.is_some() {
            self.select(terminal, selection)?;
        }
        Ok(())
    }

    pub(crate) fn select_all(&mut self, terminal: &Terminal<'_>) -> Result<()> {
        match terminal.select_all()? {
            Some(all) => self.select(terminal, Some(all)),
            None => Ok(()),
        }
    }

    /// Clears the screen and scrollback as Ghostty does: everything at a prompt, which the
    /// returned bytes have the shell draw again, or else what is above the cursor's line. A
    /// program on the alternate screen would lose track of what it drew, so that is left alone.
    pub(crate) fn clear(&mut self, terminal: &mut Terminal<'_>) -> Result<Vec<u8>> {
        if terminal.active_screen()? == Screen::Alternate {
            return Ok(Vec::new());
        }
        self.select(terminal, None)?;
        if terminal.is_cursor_at_prompt()? {
            // Clearing a screen with a prompt scrolls it into the scrollback, so that goes last.
            terminal.vt_write(b"\x1b[2J\x1b[3J");
            return Ok(b"\x0c".to_vec());
        }
        // `3J` and Kitty's delete-all leave the cursor, and deleting the lines above moves its
        // own to the top.
        terminal.vt_write(b"\x1b[3J\x1b_Ga=d,d=A,q=2\x1b\\");
        let above = terminal.cursor_y()?;
        if above > 0 {
            let column = terminal.cursor_x()? + 1;
            terminal.vt_write(format!("\x1b[H\x1b[{above}M\x1b[1;{column}H").as_bytes());
        }
        Ok(Vec::new())
    }

    /// The output of the command above the cursor's prompt, as marked by OSC 133.
    pub(crate) fn select_last_output(&mut self, terminal: &Terminal<'_>) -> Result<()> {
        let cursor_row = terminal.scrollback_rows()? as u32 + u32::from(terminal.cursor_y()?);
        // The prompt rows themselves select nothing, so look upwards for the output.
        for y in (0..=cursor_row).rev() {
            let grid_ref = terminal.grid_ref(Point::Screen(Coordinate { x: 0, y }))?;
            if let Some(output) = terminal.select_output(grid_ref)? {
                return self.select(terminal, Some(output));
            }
        }
        Ok(())
    }

    fn encode_key(&mut self, terminal: &Terminal<'_>, input: KeyInput) -> Result<Vec<u8>> {
        let option_as_alt = if input.consumed.contains(VtMods::ALT) {
            key::OptionAsAlt::False
        } else {
            key::OptionAsAlt::True
        };
        self.key_event
            .set_action(key::Action::Press)
            .set_key(input.key)
            .set_mods(input.mods)
            .set_consumed_mods(input.consumed)
            .set_unshifted_codepoint(input.unshifted)
            .set_utf8(input.text);
        let mut encoded = Vec::new();
        self.key_encoder
            .set_options_from_terminal(terminal)
            .set_macos_option_as_alt(option_as_alt)
            .encode_to_vec(&self.key_event, &mut encoded)?;
        Ok(encoded)
    }

    fn arrows(&mut self, terminal: &Terminal<'_>, arrow: Vt, count: usize) -> Result<Vec<u8>> {
        let press = KeyInput {
            key: arrow,
            mods: VtMods::empty(),
            consumed: VtMods::empty(),
            text: None,
            unshifted: '\0',
        };
        Ok(self.encode_key(terminal, press)?.repeat(count))
    }

    pub fn key(&mut self, terminal: &mut Terminal<'_>, input: KeyInput) -> Result<Vec<u8>> {
        if let Some(mut selection) = terminal.selection()? {
            match selection_adjustment(&input) {
                Some(adjustment) => {
                    selection.adjust(adjustment)?;
                    self.select(terminal, Some(selection))?;
                    if let Some(row) = Self::row_revealing(terminal, selection.end())? {
                        terminal.scroll_viewport(ScrollViewport::Row(row))?;
                    }
                    return Ok(Vec::new());
                }
                None => self.select(terminal, None)?,
            }
        }
        let encoded = self.encode_key(terminal, input)?;
        if !encoded.is_empty() {
            terminal.scroll_viewport(ScrollViewport::Bottom)?;
        }
        Ok(encoded)
    }

    /// The viewport's top row that brings an off-screen cell in at the nearest edge, as
    /// Ghostty scrolls to an adjusted selection's end.
    fn row_revealing(terminal: &Terminal<'_>, cell: GridRef<'_>) -> Result<Option<usize>> {
        if terminal
            .point_from_grid_ref(cell, Space::Viewport)?
            .is_some()
        {
            return Ok(None);
        }
        let Some(cell) = terminal.point_from_grid_ref(cell, Space::Screen)? else {
            return Ok(None);
        };
        let top = terminal.grid_ref(Point::Viewport(Coordinate { x: 0, y: 0 }))?;
        let above = terminal
            .point_from_grid_ref(top, Space::Screen)?
            .is_some_and(|top| cell.y < top.y);
        let row = if above {
            cell.y
        } else {
            (cell.y + 1).saturating_sub(terminal.rows()?.into())
        };
        Ok(Some(usize::try_from(row)?))
    }

    fn viewport_point(surface: Surface, (x, y): (f32, f32)) -> Coordinate {
        let metrics = surface.metrics;
        let origin = metrics.origin([0.0; 4]);
        let cell = |position: f32, origin: f32, size: u16, count: u16| {
            ((position - origin) / f32::from(size)).clamp(0.0, f32::from(count.saturating_sub(1)))
        };
        Coordinate {
            x: cell(x, origin.0, metrics.cell_width, surface.cols) as u16,
            y: cell(y, origin.1, metrics.cell_height, surface.rows) as u32,
        }
    }

    fn geometry(surface: Surface) -> Geometry {
        let metrics = surface.metrics;
        let padding = metrics.origin([0.0; 4]).0 as u32;
        Geometry {
            columns: surface.cols.into(),
            cell_width: metrics.cell_width.into(),
            padding_left: padding,
            screen_height: u32::from(surface.rows) * u32::from(metrics.cell_height) + 2 * padding,
        }
    }

    fn report(
        &mut self,
        terminal: &Terminal<'_>,
        surface: Surface,
        action: mouse::Action,
        button: Option<mouse::Button>,
        mods: key::Mods,
    ) -> Result<Vec<u8>> {
        let Geometry {
            columns,
            cell_width,
            padding_left: padding,
            screen_height,
            ..
        } = Self::geometry(surface);
        self.mouse_encoder
            .set_options_from_terminal(terminal)
            .set_size(mouse::EncoderSize {
                screen_width: columns * cell_width + 2 * padding,
                screen_height,
                cell_width,
                cell_height: surface.metrics.cell_height.into(),
                padding_top: padding,
                padding_bottom: padding,
                padding_right: padding,
                padding_left: padding,
            })?
            .set_any_button_pressed(self.pressed.is_some())
            .set_track_last_cell(true);
        self.mouse_event
            .set_action(action)
            .set_button(button)
            .set_mods(mods)
            .set_position(mouse::Position {
                x: self.position.0,
                y: self.position.1,
            });
        let mut encoded = Vec::new();
        self.mouse_encoder
            .encode_to_vec(&self.mouse_event, &mut encoded)?;
        Ok(encoded)
    }

    fn schedule_autoscroll(&mut self, terminal: &Terminal<'_>, now: Instant) -> Result<()> {
        self.next_autoscroll = match self.gesture.query(terminal).autoscroll()? {
            Autoscroll::None => None,
            _ => Some(now + AUTOSCROLL),
        };
        Ok(())
    }

    /// Drags the thumb, or on a press off it, centres the thumb under the pointer as macOS does.
    /// `y` is in points from the top of the terminal surface.
    pub(crate) fn drag_scrollbar(
        &mut self,
        terminal: &mut Terminal<'_>,
        phase: PointerPhase,
        y: f32,
    ) -> Result<()> {
        if phase == PointerPhase::Release {
            self.scrollbar_grab = None;
        }
        let Some(surface) = self.surface else {
            return Ok(());
        };
        if !matches!(phase, PointerPhase::Press | PointerPhase::Drag) {
            return Ok(());
        }
        let Some(scrollbar) = Scrollbar::of(terminal)? else {
            return Ok(());
        };
        let metrics = surface.metrics;
        let (track, min) = Scrollbar::track(
            surface.rows.into(),
            metrics.cell_height.into(),
            metrics.scale,
        );
        let y = y * metrics.scale - metrics.origin([0.0; 4]).1;
        let grab = match (phase, self.scrollbar_grab) {
            (PointerPhase::Drag, Some(grab)) => grab,
            (PointerPhase::Drag, None) => return Ok(()),
            _ => {
                let (top, height) = scrollbar.thumb(track, min);
                if (top..top + height).contains(&y) {
                    y - top
                } else {
                    height / 2.0
                }
            }
        };
        self.scrollbar_grab = Some(grab);
        terminal.scroll_viewport(ScrollViewport::Row(scrollbar.row_at(y - grab, track, min)))?;
        Ok(())
    }

    /// Reads from the output what libghostty doesn't report of it, once `terminal` has parsed it.
    pub(crate) fn read_output(&mut self, terminal: &Terminal<'_>, output: &[u8]) -> Result<()> {
        self.shape.track(terminal.is_mouse_tracking()?);
        self.scanner.read(output, |osc, contents| match osc {
            Osc::PointerShape => self.shape.read(contents),
            Osc::PromptMark => self.prompt_marks.read(contents),
        });
        Ok(())
    }

    /// The pointer shape the program picked, except while Shift lets a drag select text.
    pub(crate) fn pointer_shape(
        &self,
        terminal: &Terminal<'_>,
        mods: key::Mods,
    ) -> Result<Option<mouse::Shape>> {
        let shape = self.shape.picked(terminal.mouse_shape()?);
        let shift_selects = mods.contains(key::Mods::SHIFT) && !reports_presses(terminal, mods)?;
        Ok(shape.filter(|_| !shift_selects))
    }

    /// The hover at the last pointer position, when it or the link's preview changed.
    pub(crate) fn hover(
        &mut self,
        terminal: &Terminal<'_>,
        mods: key::Mods,
    ) -> Result<Option<Hover>> {
        let Some(surface) = self.surface else {
            return Ok(None);
        };
        let position = Self::viewport_point(surface, self.position);
        let clickable = if mods.contains(LINK_MODS) {
            self.clickable_at(terminal, surface, position)?
        } else {
            None
        };
        self.link = clickable.as_ref().map(|clickable| clickable.cells);
        let preview = clickable.map(|clickable| LinkPreview {
            label: clickable.label,
            near_bottom: position.y + PREVIEW_ROWS >= u32::from(surface.rows),
        });
        let hover = if self.link.is_some() {
            Hover::Link
        } else if reports_presses(terminal, mods)? {
            Hover::Report
        } else {
            Hover::Text
        };
        let changed = (hover, &preview) != (self.hover, &self.preview);
        (self.hover, self.preview) = (hover, preview);
        Ok(changed.then_some(hover))
    }

    /// The link a click with `LINK_MODS` starts on. The actor opens it instead of passing the
    /// press on, so it neither selects nor reaches a mouse-tracking program.
    pub(crate) fn link_under(
        &self,
        terminal: &Terminal<'_>,
        input: PointerInput,
    ) -> Result<Option<Target>> {
        let Some(surface) = self.surface else {
            return Ok(None);
        };
        if input.phase != PointerPhase::Press
            || input.button != Some(mouse::Button::Left)
            || !input.mods.contains(LINK_MODS)
        {
            return Ok(None);
        }
        let scale = surface.metrics.scale;
        let position = Self::viewport_point(surface, (input.x * scale, input.y * scale));
        Ok(self
            .clickable_at(terminal, surface, position)?
            .map(|clickable| clickable.target))
    }

    /// The link at `position`, or else the file that the text there names.
    fn clickable_at(
        &self,
        terminal: &Terminal<'_>,
        surface: Surface,
        position: Coordinate,
    ) -> Result<Option<Clickable>> {
        if let Some((cells, uri)) = Self::link_at(terminal, surface, position)? {
            return Ok(Some(Clickable {
                cells,
                target: link::target(&uri),
                label: uri,
            }));
        }
        let text = Self::logical_line(terminal, surface, position)?;
        let directory = (self.directory)();
        let file = link::file_at(&text.characters, text.column, directory.as_deref());
        Ok(file.and_then(|(span, path, line)| {
            let suffix = line.map_or_else(String::new, |line| format!(":{line}"));
            Some(Clickable {
                cells: text.cells(span)?,
                label: abbreviate_home(&path) + &suffix,
                target: Target::File { path, line },
            })
        }))
    }

    /// Whether this is a press of `button` that the program doesn't take.
    pub(crate) fn keeps_press(
        terminal: &Terminal<'_>,
        input: PointerInput,
        button: mouse::Button,
    ) -> Result<bool> {
        Ok(input.phase == PointerPhase::Press
            && input.button == Some(button)
            && !reports_presses(terminal, input.mods)?)
    }

    fn link_selection<'t>(
        terminal: &'t Terminal<'_>,
        surface: Surface,
        position: Coordinate,
    ) -> Result<Option<Selection<'t>>> {
        let Some(((start, end), _)) = Self::link_at(terminal, surface, position)? else {
            return Ok(None);
        };
        let columns = usize::from(surface.cols);
        let cell = |index: usize| -> Result<_> {
            let x = u16::try_from(index % columns)?;
            let y = u32::try_from(index / columns)?;
            Ok(terminal.grid_ref(Point::Viewport(Coordinate { x, y }))?)
        };
        Ok(Some(terminal.select(cell(start)?, cell(end - 1)?, false)))
    }

    /// An OSC 8 hyperlink, or else a URL in the text, which may wrap across rows, with the
    /// cells it covers.
    fn link_at(
        terminal: &Terminal<'_>,
        surface: Surface,
        position: Coordinate,
    ) -> Result<Option<(Cells, String)>> {
        let columns = usize::from(surface.cols);
        let index = |x: u16, y: u32| y as usize * columns + usize::from(x);
        let grid_ref = |x, y| terminal.grid_ref(Point::Viewport(Coordinate { x, y }));
        let uri_at = |at: usize| -> Result<Vec<u8>> {
            let mut uri = [0; 4096];
            let x = u16::try_from(at % columns)?;
            let length = grid_ref(x, u32::try_from(at / columns)?)?.hyperlink_uri(&mut uri)?;
            Ok(uri[..length].to_vec())
        };
        let at = index(position.x, position.y);
        let hyperlink = uri_at(at)?;
        if let Ok(uri) = std::str::from_utf8(&hyperlink)
            && link::openable(uri)
        {
            let cells = columns * usize::from(surface.rows);
            let mut start = at;
            while start > 0 && uri_at(start - 1)? == hyperlink {
                start -= 1;
            }
            let mut end = at + 1;
            while end < cells && uri_at(end)? == hyperlink {
                end += 1;
            }
            return Ok(Some(((start, end), uri.to_owned())));
        }
        let text = Self::logical_line(terminal, surface, position)?;
        Ok(link::url_at(&text.characters, text.column)
            .and_then(|(span, url)| Some((text.cells(span)?, url))))
    }

    /// The text of the rows that wrap into each other at `position`. What belongs to another
    /// part of a shell prompt than `position` reads as blank, as the two only sit side by side.
    fn logical_line(
        terminal: &Terminal<'_>,
        surface: Surface,
        position: Coordinate,
    ) -> Result<LogicalLine> {
        let index = |x: u16, y: u32| y as usize * usize::from(surface.cols) + usize::from(x);
        let grid_ref = |x, y| terminal.grid_ref(Point::Viewport(Coordinate { x, y }));
        let semantic = grid_ref(position.x, position.y)?
            .cell()?
            .semantic_content()?;
        let mut first = position.y;
        while first > 0 && grid_ref(0, first)?.row()?.is_wrap_continuation()? {
            first -= 1;
        }
        let mut characters = Vec::new();
        let mut indices = Vec::new();
        let mut column = 0;
        let mut y = first;
        loop {
            for x in 0..surface.cols {
                let grid_ref = grid_ref(x, y)?;
                let cell = grid_ref.cell()?;
                let spacer = matches!(cell.wide()?, CellWide::SpacerTail | CellWide::SpacerHead);
                if (x, y) == (position.x, position.y) {
                    column = characters.len().saturating_sub(usize::from(spacer));
                }
                if spacer {
                    continue;
                }
                let mut character = [' '];
                characters.push(match grid_ref.graphemes(&mut character) {
                    _ if cell.semantic_content()? != semantic => ' ',
                    Ok(_) => character[0],
                    // A cluster of several codepoints; any non-delimiter stands in for it.
                    Err(libghostty_vt::Error::OutOfSpace { .. }) => '\u{fffd}',
                    Err(error) => return Err(error.into()),
                });
                indices.push(index(x, y));
            }
            y += 1;
            if y >= surface.rows.into() || !grid_ref(0, y - 1)?.row()?.is_wrapped()? {
                break;
            }
        }
        Ok(LogicalLine {
            characters,
            indices,
            column,
        })
    }

    pub fn pointer(&mut self, terminal: &Terminal<'_>, input: PointerInput) -> Result<Vec<u8>> {
        let Some(surface) = self.surface else {
            return Ok(Vec::new());
        };
        let scale = surface.metrics.scale;
        self.position = (input.x * scale, input.y * scale);
        let viewport = Self::viewport_point(surface, self.position);
        let grid_ref_point = Point::Viewport(viewport);
        let to_report = match input.phase {
            PointerPhase::Press => {
                self.focusing = input.focuses;
                let reporting = reports_presses(terminal, input.mods)?;
                self.selecting = !reporting && input.button == Some(mouse::Button::Left);
                if self.selecting {
                    let extends = input.mods.contains(key::Mods::SHIFT)
                        && self
                            .last_press
                            .is_some_and(|last| last.elapsed() > MULTI_CLICK)
                        && self.gesture.query(terminal).click_count()? > 0
                        && terminal.selection()?.is_some();
                    if extends {
                        self.drag_selection(terminal, surface, grid_ref_point, input.mods)?;
                        return Ok(Vec::new());
                    }
                    self.last_press = Some(Instant::now());
                    let triple_click = if input.mods.intersects(key::Mods::CTRL | key::Mods::SUPER)
                    {
                        Behavior::Output
                    } else {
                        Behavior::Line
                    };
                    let behaviors = Behaviors::new()
                        .with_single_click_behavior(Behavior::Cell)
                        .with_double_click_behavior(Behavior::Word)
                        .with_triple_click_behavior(triple_click);
                    let grid_ref = terminal.grid_ref(Point::Viewport(viewport))?;
                    let mut selection = self
                        .press
                        .set_repeat_distance(f64::from(surface.metrics.cell_width))?
                        .set_time(self.started.elapsed())?
                        .set_position(self.position.0.into(), self.position.1.into())?
                        .set_behaviors(&behaviors)?
                        .apply(&mut self.gesture, terminal, grid_ref)?;
                    if self.gesture.query(terminal).click_count()? == 2
                        && let Some(link) = Self::link_selection(terminal, surface, viewport)?
                    {
                        selection = Some(link);
                    }
                    self.select(terminal, selection)?;
                    return Ok(Vec::new());
                }
                if !reporting && input.button == Some(mouse::Button::Right) {
                    self.select_under_right_click(terminal, surface, viewport)?;
                    return Ok(Vec::new());
                }
                if reporting {
                    // The program may scroll or redraw under it, and a Shift-click must not
                    // extend it once the program has the pointer.
                    if terminal.selection()?.is_some() {
                        self.select(terminal, None)?;
                    }
                    self.gesture.reset(terminal);
                    self.pressed = input.button;
                    Some((mouse::Action::Press, input.button))
                } else {
                    None
                }
            }
            PointerPhase::Drag if self.selecting => {
                self.drag_selection(terminal, surface, grid_ref_point, input.mods)?;
                return Ok(Vec::new());
            }
            PointerPhase::Drag if self.pressed.is_some() => {
                Some((mouse::Action::Motion, self.pressed))
            }
            PointerPhase::Release if self.selecting => {
                let grid_ref = terminal.grid_ref(grid_ref_point).ok();
                self.release.apply(&mut self.gesture, terminal, grid_ref)?;
                self.selecting = false;
                self.next_autoscroll = None;
                let gesture = self.gesture.query(terminal);
                let clicked = !self.focusing
                    && gesture.click_count()? > 0
                    && !gesture.dragged()?
                    && terminal.selection()?.is_none();
                return if clicked {
                    self.click_prompt(terminal, viewport)
                } else {
                    Ok(Vec::new())
                };
            }
            PointerPhase::Release if self.pressed.is_some() => {
                Some((mouse::Action::Release, self.pressed.take()))
            }
            // Rune also sends hover moves during a drag, which would read as the button lifting.
            PointerPhase::Move
                if self.pressed.is_none() && !self.selecting && terminal.is_mouse_tracking()? =>
            {
                Some((mouse::Action::Motion, None))
            }
            _ => None,
        };
        let Some((action, button)) = to_report else {
            return Ok(Vec::new());
        };
        self.report(terminal, surface, action, button, input.mods)
    }

    /// What tells the shell to move its cursor to a click at its prompt, as Ghostty does.
    fn click_prompt(&mut self, terminal: &Terminal<'_>, position: Coordinate) -> Result<Vec<u8>> {
        let Some(report) = self.prompt_marks.click else {
            return Ok(Vec::new());
        };
        if !self.click_to_move || !terminal.is_cursor_at_prompt()? {
            return Ok(Vec::new());
        }
        let clicked = terminal.grid_ref(Point::Viewport(position))?;
        let Some(click) = terminal.point_from_grid_ref(clicked, Space::Screen)? else {
            return Ok(Vec::new());
        };
        let screen_top = u32::try_from(terminal.scrollback_rows()?)?;
        let cursor = Coordinate {
            x: terminal.cursor_x()?,
            y: screen_top + u32::from(terminal.cursor_y()?),
        };
        let mut prompt = cursor.y;
        while terminal
            .grid_ref(Point::Screen(Coordinate { x: 0, y: prompt }))?
            .row()?
            .semantic_prompt()?
            != RowSemanticPrompt::Prompt
        {
            let Some(above) = prompt.checked_sub(1) else {
                return Ok(Vec::new());
            };
            prompt = above;
        }
        if click.y < prompt {
            return Ok(Vec::new());
        }
        let first_row = match report {
            PromptClick::ScreenPress => screen_top,
            PromptClick::PromptPress => prompt,
            PromptClick::Arrows => return self.arrows_between(terminal, cursor, click),
        };
        // The shell can't place a click on rows of its prompt that scrolled off the screen.
        Ok(click.y.checked_sub(first_row).map_or_else(Vec::new, |row| {
            format!("\x1b[<0;{};{}M", click.x + 1, row + 1).into_bytes()
        }))
    }

    /// The arrow keys that move the shell's cursor to `click` within the line being typed. The
    /// shell steps over each typed character, however wide, and skips what it drew around them.
    fn arrows_between(
        &mut self,
        terminal: &Terminal<'_>,
        cursor: Coordinate,
        click: Coordinate,
    ) -> Result<Vec<u8>> {
        let grid_ref = |x, y| terminal.grid_ref(Point::Screen(Coordinate { x, y }));
        let mut first = cursor.y;
        while first > 0 && grid_ref(0, first)?.row()?.is_wrap_continuation()? {
            first -= 1;
        }
        let mut stops = Vec::new();
        let mut y = first;
        loop {
            for x in 0..terminal.cols()? {
                let cell = grid_ref(x, y)?.cell()?;
                if cell.semantic_content()? == CellSemanticContent::Input
                    && matches!(cell.wide()?, CellWide::Narrow | CellWide::Wide)
                {
                    stops.push((y, x));
                }
            }
            if !grid_ref(0, y)?.row()?.is_wrapped()? {
                break;
            }
            y += 1;
        }
        let target = match grid_ref(click.x, click.y)?.cell()?.wide()? {
            CellWide::SpacerTail => (click.y, click.x.saturating_sub(1)),
            CellWide::SpacerHead => (click.y + 1, 0),
            _ => (click.y, click.x),
        };
        let cursor = (cursor.y, cursor.x);
        if target < cursor {
            let steps = stops
                .iter()
                .filter(|&&stop| (target..cursor).contains(&stop));
            return self.arrows(terminal, Vt::ArrowLeft, steps.count());
        }
        let steps = stops
            .iter()
            .filter(|&&stop| cursor < stop && stop <= target);
        // One more step leaves the last character for the end of the line.
        let past_the_end =
            stops.contains(&cursor) && stops.last().is_some_and(|&last| last < target);
        self.arrows(
            terminal,
            Vt::ArrowRight,
            steps.count() + usize::from(past_the_end),
        )
    }

    fn drag_selection(
        &mut self,
        terminal: &Terminal<'_>,
        surface: Surface,
        point: Point,
        mods: key::Mods,
    ) -> Result<()> {
        let grid_ref = terminal.grid_ref(point)?;
        let selection = self
            .drag
            .set_rectangle(mods.contains(key::Mods::ALT))?
            .set_position(self.position.0.into(), self.position.1.into())?
            .apply(
                &mut self.gesture,
                terminal,
                grid_ref,
                Self::geometry(surface),
            )?;
        self.select(terminal, selection)?;
        self.schedule_autoscroll(terminal, Instant::now())
    }

    /// Scrolls one line while a selection drag is held past the edge.
    pub(crate) fn tick_autoscroll(&mut self, terminal: &Terminal<'_>, now: Instant) -> Result<()> {
        let Some(surface) = self.surface else {
            return Ok(());
        };
        if !self.next_autoscroll.is_some_and(|due| now >= due) {
            return Ok(());
        }
        if matches!(self.gesture.query(terminal).autoscroll()?, Autoscroll::None) {
            self.next_autoscroll = None;
            return Ok(());
        }
        let viewport = Self::viewport_point(surface, self.position);
        let selection = self.autoscroll_tick.apply(
            &mut self.gesture,
            terminal,
            viewport,
            Self::geometry(surface),
        )?;
        self.select(terminal, selection)?;
        self.schedule_autoscroll(terminal, now)
    }

    /// Bytes for the program, or `None` when the wheel scrolled the viewport.
    pub(crate) fn wheel(
        &mut self,
        terminal: &mut Terminal<'_>,
        input: WheelInput,
    ) -> Result<Option<Vec<u8>>> {
        let Some(surface) = self.surface else {
            return Ok(Some(Vec::new()));
        };
        let metrics = surface.metrics;
        let line_height = f32::from(metrics.cell_height) / metrics.scale;
        let column_width = f32::from(metrics.cell_width) / metrics.scale;
        let lines = whole_lines(&mut self.wheel_remainder, input.dy / line_height);
        let columns = whole_lines(&mut self.wheel_column_remainder, input.dx / column_width);
        let mut bytes = Vec::new();
        if terminal.is_mouse_tracking()? {
            self.position = (input.x * metrics.scale, input.y * metrics.scale);
            let buttons = [
                (lines, mouse::Button::Four, mouse::Button::Five),
                (columns, mouse::Button::Six, mouse::Button::Seven),
            ];
            for (count, positive, negative) in buttons {
                let button = Some(if count > 0 { positive } else { negative });
                for _ in 0..count.unsigned_abs() {
                    for action in [mouse::Action::Press, mouse::Action::Release] {
                        bytes.extend(self.report(terminal, surface, action, button, input.mods)?);
                    }
                }
            }
            return Ok(Some(bytes));
        }
        // Only a program that tracks the mouse hears sideways scrolling.
        if lines == 0 {
            return Ok(Some(bytes));
        }
        let toward_history = lines > 0;
        if terminal.active_screen()? == Screen::Alternate && terminal.mode(Mode::ALT_SCROLL)? {
            let arrow = if toward_history {
                Vt::ArrowUp
            } else {
                Vt::ArrowDown
            };
            bytes = self.arrows(terminal, arrow, lines.unsigned_abs() as usize)?;
        } else {
            terminal.scroll_viewport(ScrollViewport::Delta(-(lines as isize)))?;
            return Ok(None);
        }
        Ok(Some(bytes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grid::new_terminal;
    use crate::grid::{DEFAULT_BG, DEFAULT_FG, GridBuilder, Presentation, rgb};
    use crate::test_support::{
        TEST_SURFACE, THEME_BLUE, THEME_RED, fractional_metrics, pointer_at, scrolled_terminal,
        wheel_by,
    };
    use std::cell::RefCell;
    use std::rc::Rc;

    fn input_for_test() -> TerminalInput {
        input_for_test_with_columns(TEST_SURFACE.cols)
    }

    fn input_for_test_with_columns(cols: u16) -> TerminalInput {
        let mut input = TerminalInput::new().unwrap();
        input.surface = Some(Surface {
            cols,
            ..TEST_SURFACE
        });
        input
    }

    fn top_line(terminal: &Terminal<'_>) -> String {
        let grid = GridBuilder::new()
            .unwrap()
            .build(terminal, 1, Presentation::default())
            .unwrap()
            .unwrap();
        grid.lines()[0].trim_end().to_owned()
    }

    fn command_press(column: u16, row: u16) -> PointerInput {
        PointerInput {
            mods: LINK_MODS,
            ..pointer_at(PointerPhase::Press, column, row)
        }
    }

    /// What a click with `LINK_MODS` opens.
    fn clicked(
        input: &TerminalInput,
        terminal: &Terminal<'_>,
        column: u16,
        row: u16,
    ) -> Option<Target> {
        input
            .link_under(terminal, command_press(column, row))
            .unwrap()
    }

    fn clicked_url(
        input: &TerminalInput,
        terminal: &Terminal<'_>,
        column: u16,
        row: u16,
    ) -> Option<String> {
        clicked(input, terminal, column, row).map(|target| match target {
            Target::Url(url) => url,
            file => panic!("{file:?}"),
        })
    }

    #[test]
    fn a_middle_click_pastes_unless_the_program_takes_it() {
        let mut terminal = new_terminal(20, 5).unwrap();
        let middle = |phase, mods| PointerInput {
            button: Some(mouse::Button::Middle),
            mods,
            ..pointer_at(phase, 1, 1)
        };
        let press = middle(PointerPhase::Press, key::Mods::empty());
        let pastes = |terminal: &Terminal<'_>, input| {
            TerminalInput::keeps_press(terminal, input, mouse::Button::Middle).unwrap()
        };
        assert!(pastes(&terminal, press));
        assert!(!pastes(
            &terminal,
            middle(PointerPhase::Release, key::Mods::empty())
        ));
        assert!(!pastes(&terminal, pointer_at(PointerPhase::Press, 1, 1)));
        terminal.vt_write(b"\x1b[?1000h");
        assert!(!pastes(&terminal, press));
        assert!(pastes(
            &terminal,
            middle(PointerPhase::Press, key::Mods::SHIFT)
        ));
    }

    #[test]
    fn command_click_finds_a_plain_text_url() {
        let mut terminal = new_terminal(20, 5).unwrap();
        terminal.vt_write(b"\r\na https://a.te/x. ok");
        let input = input_for_test();
        let link = clicked_url(&input, &terminal, 6, 1);
        assert_eq!(link.as_deref(), Some("https://a.te/x"));
        assert_eq!(clicked(&input, &terminal, 1, 1), None);
    }

    #[test]
    fn command_click_finds_a_url_containing_wide_characters() {
        let mut terminal = new_terminal(20, 5).unwrap();
        terminal.vt_write("http://a.te/日本語/x".as_bytes());
        let input = input_for_test();
        for column in [5, 12, 13, 17, 19] {
            assert_eq!(
                clicked_url(&input, &terminal, column, 0).as_deref(),
                Some("http://a.te/日本語/x"),
                "at {column}"
            );
        }
    }

    #[test]
    fn command_click_joins_a_url_wrapped_across_rows() {
        let mut terminal = new_terminal(20, 5).unwrap();
        terminal.vt_write(b"a https://example.com/long/path.\r\nnext");
        let input = input_for_test();
        for (column, row) in [(5, 0), (2, 1), (19, 0)] {
            assert_eq!(
                clicked_url(&input, &terminal, column, row).as_deref(),
                Some("https://example.com/long/path"),
                "at {column},{row}"
            );
        }
        assert_eq!(clicked(&input, &terminal, 1, 2), None);
    }

    #[test]
    fn command_click_finds_a_file_in_the_shells_directory() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("app.rs");
        std::fs::write(&path, "").unwrap();
        let mut terminal = new_terminal(20, 5).unwrap();
        terminal.vt_write(b"--> app.rs:12:5 gone.rs");
        let mut input = input_for_test();
        assert_eq!(clicked(&input, &terminal, 5, 0), None);
        let directory = root.path().to_owned();
        input.directory = Box::new(move || Some(directory.clone()));
        let file = Target::File {
            path,
            line: Some(12),
        };
        assert_eq!(clicked(&input, &terminal, 5, 0), Some(file));
        assert_eq!(clicked(&input, &terminal, 17, 0), None);
        input
            .pointer(&terminal, pointer_at(PointerPhase::Move, 5, 0))
            .unwrap();
        input.hover(&terminal, LINK_MODS).unwrap();
        assert_eq!(input.link, Some((4, 15)));
        let label = input.preview.unwrap().label;
        assert!(label.ends_with("/app.rs:12"), "{label}");
    }

    #[test]
    fn a_link_stops_where_the_prompt_meets_the_input() {
        let mut terminal = new_terminal(40, 5).unwrap();
        terminal.vt_write(b"\x1b]133;A\x07x>\x1b]133;B\x07https://a.te/x\x1b]133;C\x07y");
        let input = input_for_test_with_columns(40);
        assert_eq!(
            clicked_url(&input, &terminal, 5, 0).as_deref(),
            Some("https://a.te/x")
        );
    }

    #[test]
    fn the_preview_names_where_the_hovered_link_goes() {
        let mut terminal = new_terminal(20, 5).unwrap();
        let link = |uri: &str| format!("\x1b]8;;{uri}\x1b\\docs\x1b]8;;\x1b\\");
        let (first, second) = (link("https://a.te"), link("https://b.te"));
        terminal.vt_write(format!("{first}{second}\x1b[4;1H{first}").as_bytes());
        let mut input = input_for_test();
        let mut hover = |column, row, mods| {
            let moved = pointer_at(PointerPhase::Move, column, row);
            input.pointer(&terminal, moved).unwrap();
            let changed = input.hover(&terminal, mods).unwrap().is_some();
            (changed, input.preview.clone())
        };
        let preview = |label: &str, near_bottom| {
            Some(LinkPreview {
                label: label.to_owned(),
                near_bottom,
            })
        };
        let none = key::Mods::empty();
        assert_eq!(hover(1, 0, none), (false, None));
        let shown = preview("https://a.te", false);
        assert_eq!(hover(1, 0, LINK_MODS), (true, shown.clone()));
        assert_eq!(hover(2, 0, LINK_MODS), (false, shown));
        let next = preview("https://b.te", false);
        assert_eq!(hover(5, 0, LINK_MODS), (true, next));
        let low = preview("https://a.te", true);
        assert_eq!(hover(1, 3, LINK_MODS), (true, low));
        assert_eq!(hover(1, 3, none), (true, None));
    }

    #[test]
    fn hover_reports_only_changes_over_a_link_with_command_held() {
        let mut terminal = new_terminal(20, 5).unwrap();
        terminal.vt_write(b"a https://a.te/x ok");
        let mut input = input_for_test();
        let move_to = |input: &mut TerminalInput, column| {
            let hover = pointer_at(PointerPhase::Move, column, 0);
            input.pointer(&terminal, hover).unwrap();
        };
        let none = key::Mods::empty();
        let link = LINK_MODS;
        move_to(&mut input, 5);
        assert_eq!(input.hover(&terminal, none).unwrap(), None);
        assert_eq!(input.hover(&terminal, link).unwrap(), Some(Hover::Link));
        assert_eq!(input.hover(&terminal, link).unwrap(), None);
        move_to(&mut input, 0);
        assert_eq!(input.hover(&terminal, link).unwrap(), Some(Hover::Text));
        move_to(&mut input, 5);
        assert_eq!(input.hover(&terminal, link).unwrap(), Some(Hover::Link));
        assert_eq!(input.hover(&terminal, none).unwrap(), Some(Hover::Text));
    }

    #[test]
    fn command_hover_spans_the_cells_of_the_link_under_it() {
        let span_at = |text: &[u8], column, row| {
            let mut terminal = new_terminal(20, 5).unwrap();
            terminal.vt_write(text);
            let mut input = input_for_test();
            input
                .pointer(&terminal, pointer_at(PointerPhase::Move, column, row))
                .unwrap();
            input.hover(&terminal, LINK_MODS).unwrap();
            let hovered = input.link;
            input.hover(&terminal, key::Mods::empty()).unwrap();
            assert_eq!(input.link, None, "released");
            hovered
        };
        assert_eq!(span_at(b"a https://a.te/x ok", 5, 0), Some((2, 16)));
        assert_eq!(span_at(b"a https://a.te/x ok", 0, 0), None);
        // Wraps from row 0, column 15 onto row 1.
        let wrapped = b"abcdefghijklmn https://a.te/xyz/long ok";
        assert_eq!(span_at(wrapped, 2, 1), Some((15, 36)));
        let osc8 = b"\x1b]8;;https://b.te\x1b\\click here\x1b]8;;\x1b\\ x";
        assert_eq!(span_at(osc8, 7, 0), Some((0, 10)));
    }

    #[test]
    fn hover_reports_while_tracking_unless_shift_is_held() {
        let mut terminal = new_terminal(20, 5).unwrap();
        terminal.vt_write(b"a https://a.te/x ok");
        let mut input = input_for_test();
        input
            .pointer(&terminal, pointer_at(PointerPhase::Move, 5, 0))
            .unwrap();
        terminal.vt_write(b"\x1b[?1000h");
        let none = key::Mods::empty();
        assert_eq!(input.hover(&terminal, none).unwrap(), Some(Hover::Report));
        let shift = key::Mods::SHIFT;
        assert_eq!(input.hover(&terminal, shift).unwrap(), Some(Hover::Text));
        let link = LINK_MODS;
        assert_eq!(input.hover(&terminal, link).unwrap(), Some(Hover::Link));
        terminal.vt_write(b"\x1b[?1000l");
        assert_eq!(input.hover(&terminal, none).unwrap(), Some(Hover::Text));
    }

    #[test]
    fn command_click_prefers_an_osc_8_hyperlink() {
        let mut terminal = new_terminal(20, 5).unwrap();
        terminal.vt_write(b"\x1b]8;;https://osc.test/x\x1b\\click me\x1b]8;;\x1b\\");
        let input = input_for_test();
        let link = clicked_url(&input, &terminal, 1, 0);
        assert_eq!(link.as_deref(), Some("https://osc.test/x"));
    }

    #[test]
    fn command_click_ignores_hyperlinks_with_other_schemes() {
        let mut terminal = new_terminal(20, 5).unwrap();
        terminal.vt_write(b"\x1b]8;;ssh://host\x1b\\click me\x1b]8;;\x1b\\");
        let input = input_for_test();
        assert_eq!(clicked(&input, &terminal, 1, 0), None);
    }

    #[test]
    fn only_a_command_left_press_opens_a_link() {
        let mut terminal = new_terminal(20, 5).unwrap();
        terminal.vt_write(b"https://example.com");
        let input = input_for_test();
        let plain = pointer_at(PointerPhase::Press, 3, 0);
        assert_eq!(input.link_under(&terminal, plain).unwrap(), None);
        let release = PointerInput {
            phase: PointerPhase::Release,
            ..command_press(3, 0)
        };
        assert_eq!(input.link_under(&terminal, release).unwrap(), None);
        let right = PointerInput {
            button: Some(mouse::Button::Right),
            ..command_press(3, 0)
        };
        assert_eq!(input.link_under(&terminal, right).unwrap(), None);
    }

    fn click_at(
        input: &mut TerminalInput,
        terminal: &Terminal<'_>,
        column: u16,
        row: u16,
    ) -> String {
        let mut bytes = Vec::new();
        for phase in [PointerPhase::Press, PointerPhase::Release] {
            bytes.extend(
                input
                    .pointer(terminal, pointer_at(phase, column, row))
                    .unwrap(),
            );
        }
        bytes.escape_ascii().to_string()
    }

    fn prompt(output: &str) -> (Terminal<'static>, TerminalInput) {
        let mut terminal = new_terminal(20, 5).unwrap();
        let mut input = input_for_test();
        terminal.vt_write(output.as_bytes());
        input.read_output(&terminal, output.as_bytes()).unwrap();
        (terminal, input)
    }

    #[test]
    fn a_click_at_the_prompt_reaches_a_shell_that_takes_presses() {
        let shell = |option| {
            prompt(&format!(
                "out\r\n\x1b]133;A;click_events={option}\x07$ \x1b]133;B\x07echo"
            ))
        };
        let (terminal, mut input) = shell(1);
        assert_eq!(click_at(&mut input, &terminal, 3, 1), r"\x1b[<0;4;2M");
        assert_eq!(click_at(&mut input, &terminal, 9, 4), r"\x1b[<0;10;5M");
        assert_eq!(
            click_at(&mut input, &terminal, 1, 0),
            "",
            "above the prompt"
        );
        let (terminal, mut input) = shell(2);
        assert_eq!(click_at(&mut input, &terminal, 3, 1), r"\x1b[<0;4;1M");
    }

    #[test]
    fn a_click_moves_the_cursor_only_at_a_prompt_that_asked() {
        let (terminal, mut input) = prompt("\x1b]133;A\x07$ \x1b]133;B\x07echo");
        assert_eq!(click_at(&mut input, &terminal, 3, 0), "", "no option");
        let line = "\x1b]133;A;cl=line\x07$ \x1b]133;B\x07echo";
        let (terminal, mut input) = prompt(line);
        input.click_to_move = false;
        assert_eq!(click_at(&mut input, &terminal, 3, 0), "", "turned off");
        for (what, after) in [
            ("a running command", "\r\n\x1b]133;C\x07out"),
            ("the alternate screen", "\x1b[?1049h"),
        ] {
            let (terminal, mut input) = prompt(&format!("{line}{after}"));
            assert_eq!(click_at(&mut input, &terminal, 3, 0), "", "{what}");
        }
    }

    #[test]
    fn a_click_that_gives_the_terminal_the_keys_leaves_the_cursor() {
        let (terminal, mut input) =
            prompt("\x1b]133;A;click_events=1\x07$ \x1b]133;B\x07echo hello");
        let press = PointerInput {
            focuses: true,
            ..pointer_at(PointerPhase::Press, 3, 0)
        };
        input.pointer(&terminal, press).unwrap();
        let release = pointer_at(PointerPhase::Release, 3, 0);
        assert_eq!(input.pointer(&terminal, release).unwrap(), b"");
        // Beyond the first click's cell, or the two would make a double-click.
        assert_eq!(click_at(&mut input, &terminal, 9, 0), r"\x1b[<0;10;1M");
    }

    #[test]
    fn selecting_at_the_prompt_leaves_the_cursor() {
        let (terminal, mut input) =
            prompt("\x1b]133;A;click_events=1\x07$ \x1b]133;B\x07echo hello");
        for (phase, column) in [
            (PointerPhase::Press, 2),
            (PointerPhase::Drag, 6),
            (PointerPhase::Release, 6),
        ] {
            let sent = input.pointer(&terminal, pointer_at(phase, column, 0));
            assert_eq!(sent.unwrap(), b"");
        }
        assert_eq!(selection_text(&terminal).unwrap().as_deref(), Some("echo"));
    }

    #[test]
    fn a_click_moves_the_cursor_with_arrow_keys() {
        let arrows = |typed: &str, column, row| {
            let (terminal, mut input) =
                prompt(&format!("\x1b]133;A;cl=line\x07$ \x1b]133;B\x07{typed}"));
            let sent = click_at(&mut input, &terminal, column, row);
            let count = |arrow| sent.matches(arrow).count();
            let (left, right) = (count(r"\x1b[D"), count(r"\x1b[C"));
            assert_eq!(sent.len(), (left + right) * r"\x1b[D".len(), "{sent}");
            (left, right)
        };
        assert_eq!(arrows("echo", 3, 0), (3, 0));
        assert_eq!(arrows("echo", 0, 0), (4, 0), "on the prompt");
        assert_eq!(arrows("echo", 9, 0), (0, 0), "already at the end");
        assert_eq!(arrows("echo\x1b[4D", 4, 0), (0, 2));
        assert_eq!(arrows("echo\x1b[4D", 9, 3), (0, 4), "past the end");
        // Cells 2 to 5 hold two wide characters.
        for column in [2, 3] {
            assert_eq!(arrows("日本", column, 0), (2, 0));
        }
        for column in [4, 5] {
            assert_eq!(arrows("日本\x1b[4D", column, 0), (0, 1));
        }
        let wrapped = "abcdefghijklmnopqrstuvwxyz";
        assert_eq!(arrows(wrapped, 19, 0), (9, 0), "a wrapped line");
        let back = format!("{wrapped}\x1b[A\r\x1b[2C");
        assert_eq!(arrows(&back, 3, 1), (0, 21));
        let right_prompt = "echo\x1b7\x1b[1;18H\x1b]133;P;k=r\x07git\x1b]133;B\x07\x1b8\x1b[4D";
        assert_eq!(arrows(right_prompt, 18, 0), (0, 4), "a right prompt");
    }

    #[test]
    fn a_press_the_program_takes_clears_the_selection() {
        let mut terminal = new_terminal(20, 5).unwrap();
        terminal.vt_write(b"hello world");
        let mut input = input_for_test();
        select_hello(&terminal, &mut input);
        terminal.vt_write(b"\x1b[?1000h");
        input.selection_changed = false;
        let bytes = input
            .pointer(&terminal, pointer_at(PointerPhase::Press, 2, 1))
            .unwrap();
        assert!(!bytes.is_empty() && input.selection_changed);
        assert_eq!(selection_text(&terminal).unwrap(), None);
    }

    #[test]
    fn a_press_reports_to_a_tracking_program() {
        let mut terminal = new_terminal(20, 5).unwrap();
        terminal.vt_write(b"\x1b[?1000h\x1b[?1006h");
        let mut input = input_for_test();
        let press = input
            .pointer(&terminal, pointer_at(PointerPhase::Press, 2, 1))
            .unwrap();
        assert_eq!(press, b"\x1b[<0;3;2M");
        let release = input
            .pointer(&terminal, pointer_at(PointerPhase::Release, 2, 1))
            .unwrap();
        assert_eq!(release, b"\x1b[<0;3;2m");
    }

    #[test]
    fn cancelling_a_held_press_reports_its_release() {
        let mut terminal = new_terminal(20, 5).unwrap();
        terminal.vt_write(b"\x1b[?1000h\x1b[?1006h");
        let mut input = input_for_test();
        input
            .pointer(&terminal, pointer_at(PointerPhase::Press, 2, 1))
            .unwrap();
        assert_eq!(input.cancel_pointer(&terminal).unwrap(), b"\x1b[<0;3;2m");
        assert_eq!(input.cancel_pointer(&terminal).unwrap(), b"");
    }

    /// Rune reports a hover move alongside every drag move, and `main.rs` forwards both.
    fn report_drag(terminal: &Terminal<'_>, input: &mut TerminalInput, mods: key::Mods) -> Vec<u8> {
        let events = [
            (PointerPhase::Press, 2),
            (PointerPhase::Move, 3),
            (PointerPhase::Drag, 3),
            (PointerPhase::Move, 3),
            (PointerPhase::Release, 3),
        ];
        let mut bytes = Vec::new();
        for (phase, column) in events {
            let mut pointer = pointer_at(phase, column, 1);
            pointer.mods = mods;
            if phase == PointerPhase::Move {
                pointer.button = None;
            }
            bytes.extend(input.pointer(terminal, pointer).unwrap());
        }
        bytes
    }

    #[test]
    fn a_drag_reports_no_buttonless_motion_to_any_motion_tracking() {
        let mut terminal = new_terminal(20, 5).unwrap();
        terminal.vt_write(b"\x1b[?1003h\x1b[?1006h");
        let bytes = report_drag(&terminal, &mut input_for_test(), key::Mods::empty());
        assert_eq!(bytes, b"\x1b[<0;3;2M\x1b[<32;4;2M\x1b[<0;4;2m");
    }

    #[test]
    fn a_shift_drag_selects_without_reporting_motion() {
        let mut terminal = new_terminal(20, 5).unwrap();
        terminal.vt_write(b"\x1b[?1003h\x1b[?1006h");
        let bytes = report_drag(&terminal, &mut input_for_test(), key::Mods::SHIFT);
        assert_eq!(bytes, b"");
    }

    #[test]
    fn shift_selects_instead_of_reporting() {
        let mut terminal = new_terminal(20, 5).unwrap();
        terminal.vt_write(b"\x1b[?1000h\x1b[?1006h");
        let mut input = input_for_test();
        let mut press = pointer_at(PointerPhase::Press, 2, 1);
        press.mods = key::Mods::SHIFT;
        let bytes = input.pointer(&terminal, press).unwrap();
        assert!(bytes.is_empty() && input.selection_changed);
    }

    #[test]
    fn a_program_that_asks_for_shift_gets_its_presses() {
        let mut terminal = new_terminal(20, 5).unwrap();
        let mut input = input_for_test();
        let output = b"\x1b[?1000h\x1b[?1006h\x1b]22;pointer\x07";
        terminal.vt_write(output);
        input.read_output(&terminal, output).unwrap();
        for (request, bytes, shape) in [
            (
                &b"\x1b[>1s"[..],
                &b"\x1b[<4;3;2M"[..],
                Some(mouse::Shape::Pointer),
            ),
            (b"\x1b[>0s", b"", None),
        ] {
            terminal.vt_write(request);
            let press = shift_press(2, 1);
            assert_eq!(input.pointer(&terminal, press).unwrap(), bytes);
            assert_eq!(input.pointer_shape(&terminal, press.mods).unwrap(), shape);
        }
    }

    fn select_hello(terminal: &Terminal<'_>, input: &mut TerminalInput) {
        input
            .pointer(terminal, pointer_at(PointerPhase::Press, 0, 0))
            .unwrap();
        // A cell only joins the selection once the pointer is most of the way across it.
        let mut drag = pointer_at(PointerPhase::Drag, 4, 0);
        drag.x = 49.0;
        input.pointer(terminal, drag).unwrap();
        input
            .pointer(terminal, pointer_at(PointerPhase::Release, 4, 0))
            .unwrap();
    }

    #[test]
    fn dragging_selects_text_that_can_be_copied() {
        let mut terminal = new_terminal(20, 5).unwrap();
        terminal.vt_write(b"hello world");
        select_hello(&terminal, &mut input_for_test());
        assert_eq!(selection_text(&terminal).unwrap().as_deref(), Some("hello"));
    }

    fn click(terminal: &Terminal<'_>, input: &mut TerminalInput, pointer: PointerInput) {
        input.pointer(terminal, pointer).unwrap();
        let release = PointerInput {
            phase: PointerPhase::Release,
            ..pointer
        };
        input.pointer(terminal, release).unwrap();
    }

    fn shift_press(column: u16, row: u16) -> PointerInput {
        PointerInput {
            mods: key::Mods::SHIFT,
            ..pointer_at(PointerPhase::Press, column, row)
        }
    }

    /// Ages the last press past the double-click interval, so Shift extends rather than repeats.
    fn wait_out_multi_click(input: &mut TerminalInput) {
        input.last_press = input.last_press.map(|press| press - MULTI_CLICK);
    }

    #[test]
    fn a_shift_click_extends_the_selection_from_its_anchor() {
        let mut terminal = new_terminal(20, 5).unwrap();
        terminal.vt_write(b"hello world");
        let mut input = input_for_test();
        select_hello(&terminal, &mut input);
        wait_out_multi_click(&mut input);
        let mut extend = shift_press(10, 0);
        extend.x = 109.0;
        click(&terminal, &mut input, extend);
        let text = selection_text(&terminal).unwrap();
        assert_eq!(text.as_deref(), Some("hello world"));
    }

    #[test]
    fn a_shift_click_extends_by_the_words_a_double_click_chose() {
        let mut terminal = new_terminal(30, 5).unwrap();
        terminal.vt_write(b"one two three four");
        let mut input = input_for_test();
        click(&terminal, &mut input, pointer_at(PointerPhase::Press, 5, 0));
        click(&terminal, &mut input, pointer_at(PointerPhase::Press, 5, 0));
        assert_eq!(selection_text(&terminal).unwrap().as_deref(), Some("two"));
        wait_out_multi_click(&mut input);
        click(&terminal, &mut input, shift_press(9, 0));
        let text = selection_text(&terminal).unwrap();
        assert_eq!(text.as_deref(), Some("two three"));
    }

    pub(crate) const TWO_COMMANDS: &[u8] =
        b"\x1b]133;A\x07$ \x1b]133;B\x07one\r\n\x1b]133;C\x07out1\r\n\
        \x1b]133;D;0\x07\x1b]133;A\x07$ \x1b]133;B\x07two\r\n\x1b]133;C\x07out2a\r\nout2b\r\n\
        \x1b]133;D;0\x07\x1b]133;A\x07$ \x1b]133;B\x07";

    #[test]
    fn clearing_at_a_prompt_empties_the_terminal_and_has_the_shell_draw_again() {
        let mut terminal = scrolled_terminal();
        terminal.vt_write(TWO_COMMANDS);
        assert_eq!(input_for_test().clear(&mut terminal).unwrap(), b"\x0c");
        assert_eq!(terminal.scrollback_rows().unwrap(), 0);
        assert_eq!(screen_text(&terminal), "");
    }

    #[test]
    fn clearing_while_a_command_runs_keeps_the_cursors_line() {
        let mut terminal = scrolled_terminal();
        terminal.vt_write(b"above\r\nprogress 50%");
        let mut input = input_for_test();
        input.select_all(&terminal).unwrap();
        assert_eq!(input.clear(&mut terminal).unwrap(), b"");
        assert!(terminal.selection().unwrap().is_none());
        assert_eq!(terminal.scrollback_rows().unwrap(), 0);
        assert_eq!(screen_text(&terminal), "progress 50%");
        terminal.vt_write(b"!");
        assert_eq!(screen_text(&terminal), "progress 50%!");
        input.clear(&mut terminal).unwrap();
        assert_eq!(screen_text(&terminal), "progress 50%!");
    }

    #[test]
    fn clearing_leaves_the_alternate_screen_alone() {
        let mut terminal = scrolled_terminal();
        terminal.vt_write(b"\x1b[?1049h\x1b[Hone\r\ntwo");
        assert_eq!(input_for_test().clear(&mut terminal).unwrap(), b"");
        assert_eq!(screen_text(&terminal), "one\ntwo");
    }

    fn screen_text(terminal: &Terminal<'_>) -> String {
        let mut formatter = fmt::Formatter::new(terminal).unwrap();
        formatter.set_format(fmt::Format::Plain).unwrap();
        let bytes = formatter.format_alloc(None).unwrap();
        String::from_utf8_lossy(&bytes).trim_end().to_owned()
    }

    #[test]
    fn the_last_commands_output_can_be_selected() {
        let mut terminal = new_terminal(20, 8).unwrap();
        terminal.vt_write(TWO_COMMANDS);
        let mut input = input_for_test();
        input.select_last_output(&terminal).unwrap();
        assert!(input.selection_changed);
        assert_eq!(
            selection_text(&terminal).unwrap().as_deref(),
            Some("out2a\nout2b")
        );
    }

    #[test]
    fn a_triple_click_selects_a_line_or_with_command_the_output() {
        let triple_click = |mods| {
            let mut terminal = new_terminal(20, 8).unwrap();
            terminal.vt_write(TWO_COMMANDS);
            let mut input = input_for_test();
            for _ in 0..3 {
                let press = PointerInput {
                    mods,
                    ..pointer_at(PointerPhase::Press, 1, 3)
                };
                click(&terminal, &mut input, press);
            }
            selection_text(&terminal).unwrap()
        };
        assert_eq!(triple_click(key::Mods::empty()).as_deref(), Some("out2a"));
        for mods in [key::Mods::SUPER, key::Mods::CTRL] {
            let text = triple_click(mods);
            assert_eq!(text.as_deref(), Some("out2a\nout2b"), "{mods:?}");
        }
    }

    #[test]
    fn a_triple_click_keeps_a_lines_indentation() {
        let mut terminal = new_terminal(20, 3).unwrap();
        terminal.vt_write(b"    indented  ");
        let mut input = input_for_test();
        for _ in 0..3 {
            click(&terminal, &mut input, pointer_at(PointerPhase::Press, 1, 0));
        }
        assert_eq!(
            selection_text(&terminal).unwrap().as_deref(),
            Some("    indented")
        );
    }

    fn right_press(column: u16, row: u16) -> PointerInput {
        PointerInput {
            button: Some(mouse::Button::Right),
            ..pointer_at(PointerPhase::Press, column, row)
        }
    }

    #[test]
    fn a_right_click_selects_the_word_or_link_under_it() {
        let mut terminal = new_terminal(20, 5).unwrap();
        terminal.vt_write(b"one.two https://a.te");
        let mut input = input_for_test();
        let right_click = |input: &mut TerminalInput, column| {
            let bytes = input.pointer(&terminal, right_press(column, 0)).unwrap();
            assert!(bytes.is_empty());
            selection_text(&terminal).unwrap()
        };
        assert_eq!(right_click(&mut input, 1).as_deref(), Some("one.two"));
        // A word would stop at the `:`.
        assert_eq!(right_click(&mut input, 12).as_deref(), Some("https://a.te"));
        input.set_word_chars(&['\0', ' ', '.']).unwrap();
        assert_eq!(right_click(&mut input, 1).as_deref(), Some("one"));
    }

    #[test]
    fn a_right_click_inside_the_selection_keeps_it() {
        let mut terminal = new_terminal(20, 5).unwrap();
        terminal.vt_write(b"hello world");
        let mut input = input_for_test();
        select_hello(&terminal, &mut input);
        input.selection_changed = false;
        input.pointer(&terminal, right_press(2, 0)).unwrap();
        assert!(!input.selection_changed);
        assert_eq!(selection_text(&terminal).unwrap().as_deref(), Some("hello"));
    }

    #[test]
    fn a_right_click_goes_to_a_tracking_program_unless_shift_is_held() {
        let mut terminal = new_terminal(20, 5).unwrap();
        terminal.vt_write(b"hello world\x1b[?1000h\x1b[?1006h");
        let mut input = input_for_test();
        let bytes = input.pointer(&terminal, right_press(1, 0)).unwrap();
        assert_eq!(bytes, b"\x1b[<2;2;1M");
        assert_eq!(selection_text(&terminal).unwrap(), None);
        let shift = PointerInput {
            mods: key::Mods::SHIFT,
            ..right_press(1, 0)
        };
        assert!(input.pointer(&terminal, shift).unwrap().is_empty());
        assert_eq!(selection_text(&terminal).unwrap().as_deref(), Some("hello"));
    }

    #[test]
    fn a_double_click_stops_at_the_configured_word_chars() {
        let double_click = |word_chars: Option<&[char]>| {
            let mut terminal = new_terminal(20, 5).unwrap();
            terminal.vt_write(b"one.two three");
            let mut input = input_for_test();
            if let Some(word_chars) = word_chars {
                input.set_word_chars(word_chars).unwrap();
            }
            click(&terminal, &mut input, pointer_at(PointerPhase::Press, 1, 0));
            click(&terminal, &mut input, pointer_at(PointerPhase::Press, 1, 0));
            selection_text(&terminal).unwrap()
        };
        assert_eq!(double_click(None).as_deref(), Some("one.two"));
        let dot = ['\0', ' ', '.'];
        assert_eq!(double_click(Some(&dot)).as_deref(), Some("one"));
    }

    #[test]
    fn a_double_click_selects_a_whole_url() {
        let mut terminal = new_terminal(20, 5).unwrap();
        terminal.vt_write(b"abcdefghijklmn https://a.te/xyz/long ok");
        let mut input = input_for_test();
        click(&terminal, &mut input, pointer_at(PointerPhase::Press, 2, 1));
        click(&terminal, &mut input, pointer_at(PointerPhase::Press, 2, 1));
        let text = selection_text(&terminal).unwrap();
        assert_eq!(text.as_deref(), Some("https://a.te/xyz/long"));
    }

    #[test]
    fn select_all_takes_the_scrollback_too() {
        let terminal = scrolled_terminal();
        let mut input = input_for_test();
        input.select_all(&terminal).unwrap();
        assert!(input.selection_changed);
        let text = selection_text(&terminal).unwrap().unwrap();
        assert!(text.starts_with("line0\nline1\n"), "{text:?}");
        assert!(text.ends_with("line29"), "{text:?}");
    }

    #[test]
    fn select_all_on_a_blank_screen_selects_nothing() {
        let terminal = new_terminal(20, 5).unwrap();
        let mut input = input_for_test();
        input.select_all(&terminal).unwrap();
        assert!(!input.selection_changed);
    }

    #[test]
    fn without_prompt_marks_no_output_is_selected() {
        let mut terminal = new_terminal(20, 5).unwrap();
        terminal.vt_write(b"plain\r\n");
        let mut input = input_for_test();
        input.select_last_output(&terminal).unwrap();
        assert!(!input.selection_changed);
        assert_eq!(selection_text(&terminal).unwrap(), None);
    }

    #[test]
    fn with_no_selection_there_is_nothing_to_copy() {
        let terminal = new_terminal(20, 5).unwrap();
        assert_eq!(selection_text(&terminal).unwrap(), None);
    }

    #[test]
    fn dragging_past_the_top_scrolls_one_line_per_tick() {
        let terminal = scrolled_terminal();
        let mut input = input_for_test();
        let before = top_line(&terminal);
        input
            .pointer(&terminal, pointer_at(PointerPhase::Press, 0, 2))
            .unwrap();
        let mut drag = pointer_at(PointerPhase::Drag, 0, 0);
        drag.y = -30.0;
        input.pointer(&terminal, drag).unwrap();
        let due = input
            .next_autoscroll
            .expect("autoscroll should be scheduled");
        input.selection_changed = false;
        input.tick_autoscroll(&terminal, due - AUTOSCROLL).unwrap();
        assert!(!input.selection_changed);
        input.tick_autoscroll(&terminal, due).unwrap();
        assert!(input.selection_changed);
        let number = |line: &str| line.trim_start_matches("line").parse::<u32>().unwrap();
        assert_eq!(number(&before) - number(&top_line(&terminal)), 1);
    }

    #[test]
    fn pressing_the_track_and_dragging_the_thumb_scrolls() {
        let mut terminal = scrolled_terminal();
        let mut input = input_for_test();
        input
            .drag_scrollbar(&mut terminal, PointerPhase::Press, 0.0)
            .unwrap();
        assert_eq!(top_line(&terminal), "line0");
        input
            .drag_scrollbar(&mut terminal, PointerPhase::Drag, 100.0)
            .unwrap();
        assert_eq!(top_line(&terminal), "line26");
        input
            .drag_scrollbar(&mut terminal, PointerPhase::Release, 100.0)
            .unwrap();
        assert_eq!(input.scrollbar_grab, None);
        input
            .drag_scrollbar(&mut terminal, PointerPhase::Drag, 0.0)
            .unwrap();
        assert_eq!(top_line(&terminal), "line26");
    }

    #[test]
    fn a_scrollbar_drag_holds_until_release() {
        let mut terminal = scrolled_terminal();
        let mut input = input_for_test();
        input
            .drag_scrollbar(&mut terminal, PointerPhase::Press, 50.0)
            .unwrap();
        assert!(input.scrollbar_grab.is_some());
        input
            .drag_scrollbar(&mut terminal, PointerPhase::Release, 50.0)
            .unwrap();
        assert!(input.scrollbar_grab.is_none());
    }

    #[test]
    fn wheel_deltas_keep_their_fraction_between_events() {
        let mut remainder = 0.0;
        assert_eq!(whole_lines(&mut remainder, 0.6), 0);
        assert_eq!(whole_lines(&mut remainder, 0.6), 1);
        assert_eq!(whole_lines(&mut remainder, -2.2), -2);
    }

    #[test]
    fn the_wheel_scrolls_scrollback_on_the_primary_screen() {
        let mut terminal = scrolled_terminal();
        let before = top_line(&terminal);
        let bytes = input_for_test()
            .wheel(&mut terminal, wheel_by(60.0))
            .unwrap();
        assert_eq!(bytes, None);
        assert_ne!(top_line(&terminal), before);
    }

    #[test]
    fn the_wheel_sends_arrows_on_the_alternate_screen() {
        let mut terminal = new_terminal(20, 5).unwrap();
        terminal.vt_write(b"\x1b[?1049h");
        let bytes = input_for_test()
            .wheel(&mut terminal, wheel_by(40.0))
            .unwrap()
            .unwrap();
        assert_eq!(bytes, b"\x1b[A\x1b[A");
    }

    #[test]
    fn the_wheel_reports_buttons_to_a_tracking_program() {
        let mut terminal = new_terminal(20, 5).unwrap();
        terminal.vt_write(b"\x1b[?1000h\x1b[?1006h");
        let bytes = input_for_test()
            .wheel(&mut terminal, wheel_by(20.0))
            .unwrap()
            .unwrap();
        assert!(bytes.starts_with(b"\x1b[<64;1;1M"), "{bytes:?}");
    }

    #[test]
    fn a_sideways_wheel_reports_buttons_six_and_seven_by_columns() {
        let mut terminal = new_terminal(20, 5).unwrap();
        terminal.vt_write(b"\x1b[?1000h\x1b[?1006h");
        let mut input = input_for_test();
        let mut sideways = |dx| {
            let wheel = WheelInput {
                dx,
                ..wheel_by(0.0)
            };
            input.wheel(&mut terminal, wheel).unwrap().unwrap()
        };
        // Content moving right is a scroll to the left: button 6 (66).
        assert_eq!(sideways(10.0), b"\x1b[<66;1;1M\x1b[<66;1;1m");
        assert_eq!(sideways(-6.0), b"");
        assert_eq!(sideways(-8.0), b"\x1b[<67;1;1M\x1b[<67;1;1m");
    }

    #[test]
    fn a_sideways_wheel_leaves_an_untracked_terminal_alone() {
        let mut terminal = scrolled_terminal();
        let before = top_line(&terminal);
        let wheel = WheelInput {
            dx: 30.0,
            ..wheel_by(0.0)
        };
        let bytes = input_for_test().wheel(&mut terminal, wheel).unwrap();
        assert_eq!(bytes.as_deref(), Some(&b""[..]));
        assert_eq!(top_line(&terminal), before);
    }

    #[test]
    fn typing_returns_the_viewport_to_the_bottom() {
        let mut terminal = scrolled_terminal();
        let bottom = top_line(&terminal);
        let mut input = input_for_test();
        input.wheel(&mut terminal, wheel_by(60.0)).unwrap();
        assert_ne!(top_line(&terminal), bottom);
        input.key(&mut terminal, typed("a")).unwrap();
        assert_eq!(top_line(&terminal), bottom);
    }

    fn typed(text: &str) -> KeyInput {
        KeyInput {
            key: Vt::Unidentified,
            mods: VtMods::empty(),
            consumed: VtMods::empty(),
            text: Some(text.to_owned()),
            unshifted: '\0',
        }
    }

    fn named_key(key: Vt, mods: VtMods) -> KeyInput {
        KeyInput {
            key,
            mods,
            consumed: VtMods::empty(),
            text: None,
            unshifted: '\0',
        }
    }

    #[test]
    fn typing_or_escape_clears_the_selection() {
        let mut terminal = new_terminal(20, 5).unwrap();
        terminal.vt_write(b"hello world");
        let mut input = input_for_test();
        for key in [typed("a"), named_key(Vt::Escape, VtMods::empty())] {
            select_hello(&terminal, &mut input);
            input.selection_changed = false;
            input.key(&mut terminal, key).unwrap();
            assert!(input.selection_changed);
            assert_eq!(selection_text(&terminal).unwrap(), None);
        }
    }

    #[test]
    fn shift_arrows_adjust_a_selection_instead_of_typing() {
        let mut terminal = new_terminal(20, 5).unwrap();
        terminal.vt_write(b"hello world");
        let mut input = input_for_test();
        let shift_left = named_key(Vt::ArrowLeft, VtMods::SHIFT | VtMods::CAPS_LOCK);
        select_hello(&terminal, &mut input);
        input.selection_changed = false;
        let bytes = input.key(&mut terminal, shift_left.clone()).unwrap();
        assert!(bytes.is_empty() && input.selection_changed);
        assert_eq!(selection_text(&terminal).unwrap().as_deref(), Some("hell"));
        let control_shift_left = named_key(Vt::ArrowLeft, VtMods::SHIFT | VtMods::CTRL);
        assert!(
            !input
                .key(&mut terminal, control_shift_left)
                .unwrap()
                .is_empty()
        );
        assert_eq!(selection_text(&terminal).unwrap(), None);
        assert!(!input.key(&mut terminal, shift_left).unwrap().is_empty());
    }

    #[test]
    fn adjusting_a_selection_past_the_top_scrolls_its_end_into_view() {
        let mut terminal = scrolled_terminal();
        let mut input = input_for_test();
        let bottom = top_line(&terminal);
        click(&terminal, &mut input, pointer_at(PointerPhase::Press, 0, 0));
        click(&terminal, &mut input, pointer_at(PointerPhase::Press, 0, 0));
        input
            .key(&mut terminal, named_key(Vt::ArrowUp, VtMods::SHIFT))
            .unwrap();
        let number = |line: &str| line.trim_start_matches("line").parse::<u32>().unwrap();
        assert_eq!(number(&bottom) - number(&top_line(&terminal)), 1);
    }

    struct Replies(Rc<RefCell<Vec<u8>>>);

    impl libghostty_vt::effect::OnPtyWrite for Replies {
        fn on_pty_write<'t>(&mut self, _: &'t Terminal<'_>, data: &'t [u8]) {
            self.0.borrow_mut().extend_from_slice(data);
        }
    }

    fn terminal_capturing_replies() -> (Terminal<'static>, Rc<RefCell<Vec<u8>>>) {
        let mut terminal = new_terminal(20, 5).unwrap();
        let written = Rc::new(RefCell::new(Vec::new()));
        terminal
            .register_effects(Replies(written.clone()))
            .unwrap()
            .with_on_pty_write()
            .unwrap();
        (terminal, written)
    }

    #[test]
    fn a_bracketed_paste_is_framed_and_allowed_to_hold_newlines() {
        let (mut terminal, written) = terminal_capturing_replies();
        terminal.vt_write(b"\x1b[?2004h");
        assert!(paste_text(&mut terminal, "a\nb", false).unwrap());
        assert_eq!(written.borrow().as_slice(), b"\x1b[200~a\nb\x1b[201~");
    }

    #[test]
    fn an_unbracketed_newline_is_refused_until_allowed() {
        let (mut terminal, written) = terminal_capturing_replies();
        assert!(!paste_text(&mut terminal, "rm -rf x\n", false).unwrap());
        assert!(written.borrow().is_empty());
        assert!(paste_text(&mut terminal, "rm -rf x\n", true).unwrap());
        assert_eq!(written.borrow().as_slice(), b"rm -rf x\r");
    }

    #[test]
    fn hit_testing_finds_the_cell_drawn_at_any_scale() {
        for scale in [1.0, 1.25, 1.5, 2.0] {
            let metrics = fractional_metrics(scale);
            let surface = Surface::fit((700.0, 500.0), metrics);
            let origin = metrics.origin([0.0; 4]);
            for (col, row) in [(0, 0), (1, 3), (surface.cols - 1, surface.rows - 1)] {
                let [left, top, width, height] = metrics.cell_rect(origin, col, row);
                for (x, y) in [(left, top), (left + width / 2.0, top + height / 2.0)] {
                    let point = TerminalInput::viewport_point(surface, (x, y));
                    assert_eq!((point.x, u16::try_from(point.y)), (col, Ok(row)), "{scale}");
                }
                let just_before = TerminalInput::viewport_point(surface, (left - 0.01, top - 0.01));
                assert_eq!(just_before.x, col.saturating_sub(1), "{scale}");
            }
        }
    }

    #[test]
    fn selected_cells_swap_their_colours() {
        let mut terminal = new_terminal(20, 5).unwrap();
        terminal.vt_write(b"hello world");
        let mut builder = GridBuilder::new().unwrap();
        builder
            .build(&terminal, 1, Presentation::default())
            .unwrap();
        select_hello(&terminal, &mut input_for_test());
        builder.selection_changed();
        let grid = builder
            .build(&terminal, 2, Presentation::default())
            .unwrap()
            .unwrap();
        assert_eq!(grid.cells[0].bg, Some(rgb(DEFAULT_FG)));
        assert_eq!(grid.cells[0].fg, rgb(DEFAULT_BG));
        assert_eq!(grid.cells[6].bg, None);
        assert!(grid.cells[0].selected && grid.cells[4].selected);
        assert!(!grid.cells[5].selected && !grid.cells[6].selected);
    }

    #[test]
    fn theme_selection_colours_replace_the_swap() {
        let mut terminal = new_terminal(20, 5).unwrap();
        terminal.vt_write(b"hello world");
        let mut builder = GridBuilder::new().unwrap();
        builder.selection_background = Some(THEME_RED);
        builder.selection_foreground = Some(THEME_BLUE);
        select_hello(&terminal, &mut input_for_test());
        let grid = builder
            .build(&terminal, 1, Presentation::default())
            .unwrap()
            .unwrap();
        assert_eq!(grid.cells[0].bg, Some(rgb(THEME_RED)));
        assert_eq!(grid.cells[0].fg, rgb(THEME_BLUE));
        assert_eq!(grid.cells[6].bg, None);
    }

    #[test]
    fn the_plain_fast_path_reads_the_same_cells_as_reading_each_one() {
        let vt = concat!(
            "he\x1b[1;31mll\x1b[0m\u{4e16}o plain\r\n",
            "\x1b[1mbold\x1b[3mital\x1b[2mfaint\x1b[22;7minverse\x1b[27;8minvisible\x1b[0m\r\n",
            "\x1b[4:3;58;2;1;2;3munder\x1b[0m \x1b[9mstrike\x1b[53mover\x1b[0m\r\n",
            "\x1b[48;5;4m   \x1b[48;2;9;8;7m   \x1b[0m\x1b[44mblue bg\x1b[0m\x1b[2K\r\n",
            "\u{4e16}\u{754c}\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467} e\u{301}\u{2764}\u{fe0f}x\r\n",
            "\x1b[38;2;10;20;30mrgb \x1b[38;5;200mpalette\x1b[0m\x1b[K",
        );
        for selection_colours in [None, Some((THEME_RED, THEME_BLUE))] {
            for selected in [false, true] {
                let mut terminal = new_terminal(40, 8).unwrap();
                terminal.vt_write(vt.as_bytes());
                if selected {
                    select_hello(&terminal, &mut input_for_test());
                }
                let build = |plain_fast_path| {
                    let mut builder = GridBuilder::new().unwrap();
                    builder.plain_fast_path = plain_fast_path;
                    builder.selection_background = selection_colours.map(|colours| colours.0);
                    builder.selection_foreground = selection_colours.map(|colours| colours.1);
                    builder
                        .build(&terminal, 1, Presentation::default())
                        .unwrap()
                        .unwrap()
                };
                let (fast, slow) = (build(true), build(false));
                assert_eq!(fast.cells, slow.cells);
                assert_eq!(fast.clusters, slow.clusters);
                assert!(fast.cells.iter().any(|cell| cell.wide));
                assert!(fast.cells.iter().any(|cell| cell.spacer));
                assert!(fast.cells.iter().any(|cell| cell.cluster.is_some()));
                assert!(fast.cells.iter().any(|cell| cell.bg.is_some()));
            }
        }
    }
}
