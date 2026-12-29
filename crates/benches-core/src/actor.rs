use std::cell::RefCell;
use std::collections::VecDeque;
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::PathBuf;
use std::process::Child;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Result;
use benches_command::kill_group;
use benches_platform::Link;
use crossbeam_channel::{Receiver, Sender, never, select};
use libghostty_vt::mode::Mode;
use libghostty_vt::report::ColorScheme;
use libghostty_vt::terminal::ScrollViewport;
use libghostty_vt::{Terminal, focus, key, mouse};
use nix::errno::Errno;
use nix::pty::Winsize;
use nix::sys::signal::{Signal, killpg};
use nix::sys::termios::{LocalFlags, tcgetattr};
use nix::unistd::Pid;

use crate::config::TerminalSettings;
use crate::effects::{SessionEffects, color_scheme};
use crate::glyph_protocol::Claim;
use crate::grid::{
    ECHO_WAIT, FRAME, Grid, GridBuilder, Presentation, ScrollbarFade, Surface, apply_settings,
    erase_scrollback, new_terminal,
};
use crate::link::{Target, reported_directory};
use crate::process::shell_directory;
use crate::protocol::{Event, Msg, Scroll, Visibility};
use crate::search::Searcher;
use crate::terminal_input::{
    KeyInput, LinkPreview, PointerPhase, TerminalInput, open_link, selection_text,
};
use crate::{LogErr, Waker};

/// How long the size must hold before the program sees it, as each SIGWINCH makes inline TUIs reprint.
const RESIZE_SETTLE: Duration = Duration::from_millis(100);
/// Later than `RESIZE_SETTLE`, so background tabs' programs reprint after the shown one has.
const BACKGROUND_RESIZE_SETTLE: Duration = Duration::from_millis(400);
/// How long after a resize a program's output counts as its redraw. Shells rerun their prompt
/// first, which can be slow.
const REDRAW_WINDOW: Duration = Duration::from_millis(500);
/// How long a redraw's output must pause before it shows. Shells write one in pieces well under a
/// millisecond apart.
const REDRAW_GAP: Duration = Duration::from_millis(3);
/// The longest a redraw that never pauses, such as a flood, goes without showing.
const REDRAW_LIMIT: Duration = Duration::from_millis(24);
const HOLD_TIMEOUT: Duration = Duration::from_secs(1);
const PASTE_WAIT: Duration = Duration::from_millis(500);
const BLINK: Duration = Duration::from_millis(530);
/// Ghostty's interval for watching the terminal modes that mark a password prompt.
const PASSWORD_POLL: Duration = Duration::from_millis(200);

/// Programs reading a password turn echo off while keeping line editing, as `sudo` and `ssh` do.
fn password_prompt(master: &OwnedFd) -> bool {
    tcgetattr(master).is_ok_and(|termios| {
        termios.local_flags.contains(LocalFlags::ICANON)
            && !termios.local_flags.contains(LocalFlags::ECHO)
    })
}

fn focus_report(terminal: &Terminal<'_>, focused: bool) -> Result<Option<Vec<u8>>> {
    if !terminal.mode(Mode::FOCUS_EVENT)? {
        return Ok(None);
    }
    let event = if focused {
        focus::Event::Gained
    } else {
        focus::Event::Lost
    };
    let mut buffer = [0; 8];
    let length = event.encode(&mut buffer)?;
    Ok(Some(buffer[..length].to_vec()))
}

/// What a program that set mode 2031 is sent when the theme turns light or dark.
fn scheme_report(terminal: &Terminal<'_>, scheme: ColorScheme) -> Result<Option<Vec<u8>>> {
    if !terminal.mode(Mode::COLOR_SCHEME_REPORT)? {
        return Ok(None);
    }
    let mut buffer = [0; 16];
    let length = scheme.encode(&mut buffer)?;
    Ok(Some(buffer[..length].to_vec()))
}

pub fn store(slot: &Mutex<Arc<Grid>>, grid: Grid) {
    *slot.lock().unwrap_or_else(PoisonError::into_inner) = Arc::new(grid);
}

/// Holds a new grid size until it stops changing, so a sidebar slide or window drag sends one SIGWINCH.
#[derive(Default)]
struct ResizeDebounce {
    pending: Option<Surface>,
    applied: Option<Surface>,
    due: Option<Instant>,
}

impl ResizeDebounce {
    /// The first size, and changes that keep the grid size, apply at once.
    fn request(&mut self, surface: Surface, now: Instant, shown: bool) {
        let same_grid = self
            .applied
            .is_none_or(|applied| (applied.cols, applied.rows) == (surface.cols, surface.rows));
        self.pending = Some(surface);
        let settle = if shown {
            RESIZE_SETTLE
        } else {
            BACKGROUND_RESIZE_SETTLE
        };
        self.due = Some(if same_grid { now } else { now + settle });
    }

    /// Applies a pending size at once, for a tab about to be shown.
    fn hurry(&mut self, now: Instant) {
        self.due = self.due.map(|due| due.min(now));
    }

    fn take_due(&mut self, now: Instant) -> Option<Surface> {
        if self.due.is_none_or(|due| now < due) {
            return None;
        }
        self.due = None;
        self.applied = self.pending.take();
        self.applied
    }
}

/// Holds frames while a program redraws after a resize. Shells return the cursor to the start of the
/// line before they rewrite the prompt, and a frame between the two makes it jump there and back.
#[derive(Default)]
struct RedrawSettle {
    window_end: Option<Instant>,
    /// When the first output not yet shown arrived.
    started: Option<Instant>,
    due: Option<Instant>,
}

impl RedrawSettle {
    fn resized(&mut self, now: Instant) {
        self.window_end = Some(now + REDRAW_WINDOW);
    }

    fn output(&mut self, now: Instant) {
        if self.window_end.is_some_and(|end| now < end) {
            let started = *self.started.get_or_insert(now);
            self.due = Some((now + REDRAW_GAP).min(started + REDRAW_LIMIT));
        }
    }

    fn shown(&mut self) {
        self.started = None;
        self.due = None;
    }
}

pub struct Actor {
    pub cols: u16,
    pub rows: u16,
    pub output: Receiver<Vec<u8>>,
    pub commands: Receiver<Msg>,
    pub input: Sender<Vec<u8>>,
    pub child: Child,
    pub pid: Arc<Mutex<Option<i32>>>,
    pub master: OwnedFd,
    pub slot: Arc<Mutex<Arc<Grid>>>,
    pub alerted: Arc<AtomicBool>,
    pub hover: Arc<AtomicU8>,
    pub pointer_shape: Arc<Mutex<Option<mouse::Shape>>>,
    pub link_preview: Arc<Mutex<Option<LinkPreview>>>,
    pub reported_cwd: Arc<Mutex<Option<PathBuf>>>,
    pub events: Sender<Event>,
    pub waker: Waker,
    pub settings: TerminalSettings,
}

impl Actor {
    fn update_hover(
        &self,
        input: &mut TerminalInput,
        terminal: &Terminal<'_>,
        mods: key::Mods,
        shown: bool,
    ) {
        if !shown {
            return;
        }
        if let Some(Some(hover)) = input.hover(terminal, mods).log_err("find hover") {
            self.hover.store(hover as u8, Ordering::Release);
            *(self.link_preview.lock()).unwrap_or_else(PoisonError::into_inner) =
                input.preview.clone();
            self.emit(Event::Hover);
        }
        if let Some(shape) = input
            .pointer_shape(terminal, mods)
            .log_err("read pointer shape")
        {
            let mut shown = (self.pointer_shape.lock()).unwrap_or_else(PoisonError::into_inner);
            if std::mem::replace(&mut *shown, shape) != shape {
                self.emit(Event::Hover);
            }
        }
    }

    fn emit(&self, event: Event) {
        self.events.send(event).log_err("queue event");
        (self.waker)();
    }

    /// Linux's primary selection holds whatever was last selected, for a middle click to paste.
    fn offer_primary(&self, terminal: &Terminal<'_>) {
        if cfg!(target_os = "linux")
            && let Some(Some(text)) = selection_text(terminal).log_err("read selection")
            && !text.is_empty()
        {
            self.emit(Event::Selected(text));
        }
    }

    fn apply_resize(&self, terminal: &mut Terminal<'_>, surface: Surface) {
        let Surface {
            cols,
            rows,
            metrics,
        } = surface;
        let (cell_width, cell_height) = (metrics.cell_width, metrics.cell_height);
        terminal
            .resize(cols, rows, u32::from(cell_width), u32::from(cell_height))
            .log_err("resize terminal");
        let size = Winsize {
            ws_col: cols,
            ws_row: rows,
            ws_xpixel: cols.saturating_mul(cell_width),
            ws_ypixel: rows.saturating_mul(cell_height),
        };
        // SAFETY: `master` is an open PTY and `size` outlives the call.
        if unsafe { libc::ioctl(self.master.as_raw_fd(), libc::TIOCSWINSZ as _, &size) } < 0 {
            eprintln!("benches: set PTY size: {}", std::io::Error::last_os_error());
        }
    }

    pub fn run(&mut self) -> Result<()> {
        let mut terminal = new_terminal(self.cols, self.rows)?;
        apply_settings(&mut terminal, &self.settings)?;
        let mut builder = GridBuilder::new()?;
        builder.set_selection_colors(&self.settings.theme);
        let publisher = Rc::new(RefCell::new(Publisher {
            builder,
            slot: self.slot.clone(),
            waker: self.waker.clone(),
            generation: 0,
            next_frame: Instant::now(),
            redraw: RedrawSettle::default(),
            hold_started: None,
            presentation: Presentation::default(),
            next_blink: None,
            visibility: Visibility::Shown,
            failing: false,
        }));

        let mut effects = SessionEffects::new(self.input.clone(), &self.settings);
        effects.render_hold = Some(Box::new({
            let publisher = publisher.clone();
            move |terminal, held| {
                let mut publisher = publisher.borrow_mut();
                publisher.hold_started = held.then(Instant::now);
                // Keep the finished frame from before the hold, or a program that redraws constantly looks frozen.
                if held && publisher.visible() && Instant::now() >= publisher.frame_due() {
                    publisher.publish_logged(terminal);
                }
            }
        }));
        effects.install(&mut terminal)?;
        let hostname = nix::unistd::gethostname()
            .log_err("read hostname")
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut title_changed = false;
        let mut progress = None;
        let mut progress_due: Option<Instant> = None;
        let mut program_state = None;
        let mut echo_due: Option<Instant> = None;
        let mut notified = false;

        let mut input = TerminalInput::new()?;
        input.set_word_chars(&self.settings.selection_word_chars)?;
        input.click_to_move = self.settings.click_to_move;
        input.directory = Box::new({
            let (reported, pid) = (self.reported_cwd.clone(), self.pid.clone());
            move || shell_directory(&reported, &pid)
        });
        let mut glyph_messages = Claim::default();
        let mut searcher = Searcher::default();
        let mut fade = ScrollbarFade::default();
        fade.follow(&terminal);
        let mut scrollbar_hovered = false;
        let mut mods = key::Mods::empty();
        let mut resize = ResizeDebounce::default();
        let mut pastes = PasteQueue::default();
        let mut dirty = true;
        // libghostty keeps no timer for animated images; this clock and the due time drive it.
        let animation_epoch = Instant::now();
        let mut animation_due: Option<Instant> = None;
        let mut tick_animation = true;
        let mut next_password_check = Instant::now();
        let mut titles = Titles {
            sent: String::new(),
            next: Instant::now(),
        };
        loop {
            let now = Instant::now();
            let publisher_deadline = publisher.borrow().deadline(dirty, now);
            let visibility = publisher.borrow().visibility;
            let takes_keys = publisher.borrow().takes_keys();
            let wait = [
                input.next_autoscroll,
                resize.due,
                pastes.due,
                fade.next_change(now),
                animation_due.filter(|_| visibility == Visibility::Shown),
                titles.due(visibility).filter(|_| title_changed),
                progress_due,
                echo_due,
                takes_keys.then_some(next_password_check),
            ]
            .into_iter()
            .flatten()
            .fold(publisher_deadline, Instant::min)
            .saturating_duration_since(now);
            let mut keys = Vec::new();
            select! {
                recv(self.output) -> bytes => match bytes {
                    Ok(mut bytes) => {
                        glyph_messages.claim(&mut bytes);
                        terminal.vt_write(&bytes);
                        publisher.borrow_mut().redraw.output(Instant::now());
                        input.read_output(&terminal, &bytes).log_err("read output");
                        let effects = SessionEffects::of(&mut terminal)?;
                        let reported = std::mem::take(&mut effects.reported);
                        publisher.borrow_mut().builder.set_glyphs(&effects.glyphs);
                        let state = effects.program_state;
                        if std::mem::replace(&mut program_state, state) != state {
                            self.emit(Event::ProgramState(state));
                        }
                        // Before drawing the prompt, fish scrolls the rows above its last one,
                        // which clearing left blank, into the scrollback.
                        if reported.prompt_redrawn {
                            erase_scrollback(&mut terminal).log_err("erase scrollback");
                        }
                        for event in reported.clipboard {
                            self.emit(event);
                        }
                        if reported.pwd_changed {
                            let directory = terminal
                                .pwd()
                                .log_err("read reported directory")
                                .and_then(|reported| reported_directory(reported, &hostname));
                            *self.reported_cwd.lock().unwrap_or_else(PoisonError::into_inner) = directory;
                        }
                        title_changed |= reported.title_changed;
                        if publisher.borrow().visible() {
                            fade.follow(&terminal);
                        }
                        // A program turns mouse tracking on and off under a still pointer.
                        self.update_hover(&mut input, &terminal, mods, publisher.borrow().visible());
                        dirty = true;
                        tick_animation = true;
                        if (reported.alerted || reported.finished.iter().any(|command| command.long))
                            && !publisher.borrow().visible()
                            && !self.alerted.swap(true, Ordering::AcqRel)
                        {
                            (self.waker)();
                        }
                        let seen = {
                            let publisher = publisher.borrow();
                            publisher.visible() && publisher.presentation.focused
                        };
                        if reported.alerted && !seen && !notified {
                            notified = true;
                            let (title, body) = reported.notice.unwrap_or_default();
                            self.emit(Event::Notify { title, body });
                        }
                        if let Some(reported) = reported.progress {
                            progress_due = reported.map(|_| Instant::now() + self.settings.progress_timeout);
                            // Programs repeat their progress to keep it from going stale.
                            if std::mem::replace(&mut progress, reported) != reported {
                                self.emit(Event::Progress(reported));
                            }
                        }
                        for command in reported.finished {
                            self.emit(Event::CommandFinished {
                                failed: command.failed,
                            });
                        }
                    }
                    Err(_) => {
                        self.output = never();
                        if progress_due.take().is_some() {
                            self.emit(Event::Progress(None));
                        }
                        let effects = SessionEffects::of(&mut terminal)?;
                        effects.end_program();
                        if effects.program_state != program_state {
                            self.emit(Event::ProgramState(effects.program_state));
                        }
                        forget(&self.pid);
                        if let Some(status) = self.child.wait().log_err("wait for process") {
                            self.emit(Event::Exited(status));
                        }
                        terminal.vt_write(b"\r\n[process exited]\r\n");
                        dirty = true;
                    }
                },
                recv(self.commands) -> command => match command {
                    Ok(Msg::Key(key)) => keys.extend(pastes.hold(key)),
                    Ok(Msg::Pointer(pointer)) => {
                        let selected = input.selecting && pointer.phase == PointerPhase::Release;
                        if let Some(Some(target)) =
                            input.link_under(&terminal, pointer).log_err("find link")
                        {
                            match target {
                                Target::Url(url) => open_link(Link::Url(url)),
                                Target::File { path, line } => self.emit(Event::OpenFile {
                                    path,
                                    line,
                                    preview: pointer.mods.contains(key::Mods::SHIFT),
                                }),
                            }
                        } else if let Some(bytes) = input.pointer(&terminal, pointer).log_err("handle pointer")
                            && !bytes.is_empty()
                        {
                            self.input.send(bytes).log_err("queue mouse report");
                        }
                        let menu = TerminalInput::keeps_press(&terminal, pointer, mouse::Button::Right)
                            .log_err("handle right click")
                            == Some(true);
                        if selected || (menu && input.selection_changed) {
                            self.offer_primary(&terminal);
                        }
                        if menu {
                            let selected = terminal.selection().log_err("read selection").flatten().is_some();
                            self.emit(Event::ContextMenu { selected });
                        }
                        if TerminalInput::keeps_press(&terminal, pointer, mouse::Button::Middle).log_err("handle middle click") == Some(true) {
                            pastes.expect(Instant::now());
                            self.emit(Event::PastePrimary);
                        }
                        mods = pointer.mods;
                        self.update_hover(&mut input, &terminal, mods, publisher.borrow().visible());
                    }
                    Ok(Msg::Wheel(wheel)) => {
                        match input.wheel(&mut terminal, wheel).log_err("handle wheel") {
                            Some(Some(bytes)) if !bytes.is_empty() => {
                                self.input.send(bytes).log_err("queue wheel input");
                            }
                            // Shown even when the viewport is already at an end, as macOS does.
                            Some(None) => fade.show(Instant::now()),
                            _ => {}
                        }
                        // Scrolling moves another link, or none, under the pointer.
                        self.update_hover(&mut input, &terminal, mods, publisher.borrow().visible());
                        dirty = true;
                    }
                    Ok(Msg::Scrollbar { phase, y }) => {
                        input.drag_scrollbar(&mut terminal, phase, y).log_err("drag scrollbar");
                        dirty = true;
                    }
                    Ok(Msg::ScrollbarHover(hovered)) => scrollbar_hovered = hovered,
                    Ok(Msg::Modifiers(held)) => {
                        mods = held;
                        self.update_hover(&mut input, &terminal, mods, publisher.borrow().visible());
                    }
                    Ok(Msg::Copy) => {
                        if let Some(Some(text)) = selection_text(&terminal).log_err("copy selection") {
                            self.emit(Event::Copied(text));
                        }
                    }
                    Ok(Msg::Scroll(scroll)) => {
                        terminal.scroll_viewport(match scroll {
                            Scroll::Prompts(delta) => ScrollViewport::DeltaPrompt(delta),
                            Scroll::Pages(delta) => {
                                ScrollViewport::Delta(delta * isize::try_from(terminal.rows()?)?)
                            }
                            Scroll::Top => ScrollViewport::Top,
                            Scroll::Bottom => ScrollViewport::Bottom,
                        })?;
                        fade.show(Instant::now());
                        // Scrolling moves another link, or none, under the pointer.
                        self.update_hover(&mut input, &terminal, mods, publisher.borrow().visible());
                        dirty = true;
                    }
                    Ok(Msg::Clear) => {
                        if let Some(bytes) = input.clear(&mut terminal).log_err("clear")
                            && !bytes.is_empty()
                        {
                            SessionEffects::of(&mut terminal)?.redrawing_prompt = true;
                            self.input.send(bytes).log_err("queue repaint");
                        }
                        dirty = true;
                    }
                    Ok(Msg::SelectAll) => {
                        input.select_all(&terminal).log_err("select all");
                        self.offer_primary(&terminal);
                    }
                    Ok(Msg::SelectLastOutput) => {
                        input.select_last_output(&terminal).log_err("select output");
                        dirty = true;
                    }
                    Ok(Msg::ClipboardReply { read, answer }) => {
                        self.input.send(read.answer(answer.as_ref().map_err(|error| *error))).log_err("queue clipboard reply");
                    }
                    Ok(Msg::Focus(focused)) => {
                        let mut publisher = publisher.borrow_mut();
                        if focused && publisher.visible() {
                            notified = false;
                        }
                        publisher.presentation.focused = focused;
                        publisher.restart_blink(Instant::now());
                        dirty = true;
                        if let Some(Some(report)) = focus_report(&terminal, focused).log_err("encode focus report") {
                            self.input.send(report).log_err("queue focus report");
                        }
                    }
                    Ok(Msg::ExpectPaste) => pastes.expect(Instant::now()),
                    Ok(Msg::Paste { text, allow_unsafe }) => {
                        if !text.is_empty() {
                            match SessionEffects::paste(&mut terminal, &text, allow_unsafe).log_err("paste") {
                                Some(true) => {
                                    publisher.borrow_mut().restart_blink(Instant::now());
                                    dirty = true;
                                }
                                Some(false) => {
                                    self.emit(Event::PasteRejected(text));
                                }
                                None => {}
                            }
                        }
                        keys = pastes.arrived(Instant::now());
                    }
                    Ok(Msg::Search(query)) => {
                        searcher.set(&mut terminal, &query).log_err("search");
                        dirty = true;
                    }
                    Ok(Msg::SearchStep { older }) => {
                        searcher.step(&mut terminal, older).log_err("step search");
                        dirty = true;
                    }
                    Ok(Msg::Resize(surface)) => {
                        resize.request(surface, Instant::now(), publisher.borrow().visible());
                    }
                    Ok(Msg::Stop) => terminate(&mut self.child, &self.pid),
                    Ok(Msg::Configure(settings)) => {
                        let scheme = color_scheme(&settings.theme);
                        let scheme_changed = scheme != color_scheme(&self.settings.theme);
                        self.settings = settings;
                        apply_settings(&mut terminal, &self.settings).log_err("apply settings");
                        if scheme_changed
                            && let Some(Some(report)) =
                                scheme_report(&terminal, scheme).log_err("encode color scheme report")
                        {
                            self.input.send(report).log_err("queue color scheme report");
                        }
                        if let Some(effects) = SessionEffects::of(&mut terminal).log_err("configure effects") {
                            effects.configure(&self.settings);
                        }
                        publisher.borrow_mut().builder.set_selection_colors(&self.settings.theme);
                        input
                            .set_word_chars(&self.settings.selection_word_chars)
                            .log_err("set word chars");
                        input.click_to_move = self.settings.click_to_move;
                        dirty = true;
                    }
                    Ok(Msg::Visibility(visibility)) => {
                        if visibility == Visibility::Shown {
                            self.alerted.store(false, Ordering::Release);
                            resize.hurry(Instant::now());
                        }
                        // Output while not shown didn't follow the viewport, so it mustn't read as a scroll.
                        fade.hide(&terminal);
                        // The UI's hover and pointer move to whichever session takes this one's place.
                        if visibility != Visibility::Shown {
                            scrollbar_hovered = false;
                            if let Some(release) = input.cancel_pointer(&terminal).log_err("cancel pointer")
                                && !release.is_empty()
                            {
                                self.input.send(release).log_err("queue mouse release");
                            }
                            mods = key::Mods::empty();
                            self.update_hover(&mut input, &terminal, mods, publisher.borrow().visible());
                        }
                        publisher.borrow_mut().visibility = visibility;
                        dirty = true;
                        tick_animation = true;
                    }
                    Err(_) => return Ok(()),
                },
                default(wait) => {}
            }
            keys.extend(pastes.take_overdue(Instant::now()));
            for key in keys {
                if let Some(encoded) = input.key(&mut terminal, key).log_err("encode key")
                    && !encoded.is_empty()
                {
                    self.input.send(encoded).log_err("queue key input");
                    publisher.borrow_mut().restart_blink(Instant::now());
                    // Publishing before the echo would make the echo wait for the next frame.
                    echo_due = Some(Instant::now() + ECHO_WAIT);
                }
            }
            if echo_due.is_some_and(|due| Instant::now() >= due) {
                echo_due = None;
                dirty = true;
            }
            if progress_due.is_some_and(|due| Instant::now() >= due) {
                progress_due = None;
                progress = None;
                self.emit(Event::Progress(None));
            }
            // libghostty only exposes a new title once the write that set it returns.
            let visibility = publisher.borrow().visibility;
            if title_changed
                && titles
                    .due(visibility)
                    .is_some_and(|due| Instant::now() >= due)
            {
                title_changed = false;
                if let Some(title) = terminal.title().log_err("read title")
                    && let Some(title) = titles.send(title, Instant::now())
                {
                    self.emit(Event::Title(title));
                }
            }
            // Before borrowing the publisher: a resize ends any render hold through its callback.
            if let Some(surface) = resize.take_due(Instant::now()) {
                self.apply_resize(&mut terminal, surface);
                fade.follow(&terminal);
                input.surface = Some(surface);
                // Without a surface there was no hover, so tracking that began earlier shows now.
                self.update_hover(&mut input, &terminal, mods, publisher.borrow().visible());
                {
                    let mut publisher = publisher.borrow_mut();
                    publisher.presentation.metrics = surface.metrics;
                    publisher.redraw.resized(Instant::now());
                }
                dirty = true;
            }
            let mut publisher = publisher.borrow_mut();
            if publisher.takes_keys() && Instant::now() >= next_password_check {
                next_password_check = Instant::now() + PASSWORD_POLL;
                let password_input = password_prompt(&self.master);
                dirty |= publisher.presentation.password_input != password_input;
                publisher.presentation.password_input = password_input;
            }
            dirty |= publisher.tick_blink(Instant::now());
            // Output may have started an animation, which only a tick reveals.
            if publisher.visible()
                && (tick_animation || animation_due.is_some_and(|due| Instant::now() >= due))
            {
                tick_animation = false;
                let elapsed = animation_epoch.elapsed().as_millis() as u64;
                animation_due = terminal
                    .kitty_graphics()
                    .and_then(|mut graphics| graphics.tick_animation(elapsed))
                    .log_err("tick animations")
                    .flatten()
                    .map(|next| animation_epoch + Duration::from_millis(next));
                dirty |= animation_due.is_some();
            }
            if publisher.visible() {
                let held = scrollbar_hovered || input.scrollbar_grab.is_some();
                let opacity = fade.opacity(&terminal, held, Instant::now());
                let presentation = &mut publisher.presentation;
                dirty |= (presentation.scrollbar_opacity, presentation.scrollbar_wide)
                    != (opacity, held);
                (presentation.scrollbar_opacity, presentation.scrollbar_wide) = (opacity, held);
            }
            let presentation = &mut publisher.presentation;
            dirty |= presentation.link != input.link;
            presentation.link = input.link;
            input
                .tick_autoscroll(&terminal, Instant::now())
                .log_err("autoscroll selection");
            if std::mem::take(&mut input.selection_changed) {
                publisher.builder.selection_changed();
                dirty = true;
            }
            if publisher
                .hold_started
                .is_some_and(|started| started.elapsed() >= HOLD_TIMEOUT)
            {
                // Doesn't invoke the hold callback, so the publisher is released by hand.
                terminal
                    .set_mode(Mode::SYNC_OUTPUT, false)
                    .log_err("end expired render hold");
                publisher.hold_started = None;
            }
            // A selection must track the pointer even while a program is holding its frame.
            let held = publisher.hold_started.is_some() && !input.selecting;
            if dirty && !held && publisher.visible() && Instant::now() >= publisher.frame_due() {
                if let Some((highlights, found)) =
                    terminal.cols().log_err("read columns").and_then(|cols| {
                        searcher
                            .highlights(&mut terminal, cols)
                            .log_err("find matches")
                    })
                {
                    publisher.builder.set_search(highlights, found);
                }
                // A failed publish stays dirty so the next frame retries, rather than ending the tab.
                dirty = !publisher.publish_logged(&terminal);
                echo_due = None;
            }
        }
    }
}

/// Holds the keys typed while the UI reads the clipboard for a paste, so they reach the program
/// after its text.
#[derive(Default)]
struct PasteQueue {
    /// The keys typed after each paste still being read, oldest paste first.
    waiting: VecDeque<Vec<KeyInput>>,
    /// When to stop waiting, as another app can be slow to hand over its clipboard.
    due: Option<Instant>,
}

impl PasteQueue {
    fn expect(&mut self, now: Instant) {
        self.waiting.push_back(Vec::new());
        self.due.get_or_insert(now + PASTE_WAIT);
    }

    /// Keeps the key if a paste is on its way, else hands it back to send.
    fn hold(&mut self, key: KeyInput) -> Option<KeyInput> {
        match self.waiting.back_mut() {
            Some(keys) => {
                keys.push(key);
                None
            }
            None => Some(key),
        }
    }

    /// The keys typed between the oldest paste, which has arrived, and the next one.
    fn arrived(&mut self, now: Instant) -> Vec<KeyInput> {
        let keys = self.waiting.pop_front().unwrap_or_default();
        self.due = (!self.waiting.is_empty()).then(|| now + PASTE_WAIT);
        keys
    }

    /// Every held key, once the oldest paste has taken too long.
    fn take_overdue(&mut self, now: Instant) -> Vec<KeyInput> {
        if self.due.take_if(|due| now >= *due).is_none() {
            return Vec::new();
        }
        self.waiting.drain(..).flatten().collect()
    }
}

/// Sends program titles at most once a frame, and none while hidden, as animated titles can change constantly.
struct Titles {
    sent: String,
    next: Instant,
}

impl Titles {
    /// When a changed title may next be sent, or `None` while hidden.
    fn due(&self, visibility: Visibility) -> Option<Instant> {
        (visibility != Visibility::Hidden).then_some(self.next)
    }

    /// The title to send, unless it is the one sent last, as shells often repeat it on every prompt.
    fn send(&mut self, title: &[u8], now: Instant) -> Option<String> {
        if title == self.sent.as_bytes() {
            return None;
        }
        self.sent = String::from_utf8_lossy(title).into_owned();
        self.next = now + FRAME;
        Some(self.sent.clone())
    }
}

struct Publisher {
    builder: GridBuilder,
    slot: Arc<Mutex<Arc<Grid>>>,
    waker: Waker,
    generation: u64,
    next_frame: Instant,
    redraw: RedrawSettle,
    hold_started: Option<Instant>,
    presentation: Presentation,
    next_blink: Option<Instant>,
    visibility: Visibility,
    failing: bool,
}

impl Publisher {
    fn visible(&self) -> bool {
        self.visibility == Visibility::Shown
    }

    fn takes_keys(&self) -> bool {
        self.visible() && self.presentation.focused
    }

    /// When the next frame may be published.
    fn frame_due(&self) -> Instant {
        self.redraw
            .due
            .map_or(self.next_frame, |due| due.max(self.next_frame))
    }

    fn deadline(&self, dirty: bool, now: Instant) -> Instant {
        let deadline = match self.hold_started {
            Some(started) => started + HOLD_TIMEOUT,
            None if dirty && self.visible() => self.frame_due(),
            None => now + Duration::from_secs(3600),
        };
        self.next_blink
            .filter(|_| self.visible())
            .map_or(deadline, |blink| deadline.min(blink))
    }

    fn tick_blink(&mut self, now: Instant) -> bool {
        if !self.visible() || !self.next_blink.is_some_and(|blink| now >= blink) {
            return false;
        }
        self.presentation.cursor_on = !self.presentation.cursor_on;
        self.next_blink = Some(now + BLINK);
        true
    }

    /// Keeps the cursor solid while the user is typing.
    fn restart_blink(&mut self, now: Instant) {
        if self.next_blink.is_some() {
            self.presentation.cursor_on = true;
            self.next_blink = Some(now + BLINK);
        }
    }

    /// A publish that keeps failing is retried every frame, so only the first failure of a streak is logged.
    fn publish_logged(&mut self, terminal: &Terminal<'_>) -> bool {
        match self.publish(terminal) {
            Ok(()) => {
                self.note_publish(false);
                true
            }
            Err(error) => {
                if self.note_publish(true) {
                    eprintln!("benches: publish: {error:#}");
                }
                false
            }
        }
    }

    /// Records an attempt's outcome; true when it is the first failure since a success.
    fn note_publish(&mut self, failed: bool) -> bool {
        let first_failure = failed && !self.failing;
        self.failing = failed;
        first_failure
    }

    fn publish(&mut self, terminal: &Terminal<'_>) -> Result<()> {
        let now = Instant::now();
        self.next_frame = now + FRAME;
        self.redraw.shown();
        let Some(grid) = self
            .builder
            .build(terminal, self.generation + 1, self.presentation)?
        else {
            self.next_frame = now;
            return Ok(());
        };
        if grid.cursor_blinking && self.presentation.focused {
            self.next_blink.get_or_insert(now + BLINK);
        } else {
            self.next_blink = None;
            self.presentation.cursor_on = true;
        }
        self.generation = grid.generation;
        store(&self.slot, grid);
        (self.waker)();
        Ok(())
    }
}

fn signal_group(group: Pid, signal: Signal) {
    if let Err(error) = killpg(group, signal)
        && error != Errno::ESRCH
    {
        eprintln!("benches: signal process group: {error}");
    }
}

/// Call before reaping `Child`, which frees its pid for reuse.
pub(crate) fn forget(pid: &Mutex<Option<i32>>) {
    *pid.lock().unwrap_or_else(PoisonError::into_inner) = None;
}

pub fn terminate(child: &mut Child, pid: &Mutex<Option<i32>>) {
    forget(pid);
    // Also true once the actor has reaped the process, whose pid may have been reused.
    if matches!(child.try_wait(), Ok(Some(_))) {
        return;
    }
    let group = Pid::from_raw(child.id() as i32);
    signal_group(group, Signal::SIGHUP);
    for _ in 0..50 {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
    kill_group(group.as_raw()).log_err("kill process group");
    child.wait().log_err("wait for process");
}

#[cfg(test)]
mod tests {
    use std::os::unix::process::CommandExt;
    use std::process::Command;

    use super::*;
    use crate::grid::Metrics;
    use crate::test_support::TEST_SURFACE;

    #[test]
    fn terminate_kills_processes_the_group_was_starting() {
        // Ignoring SIGHUP leaves the ending to SIGKILL, and macOS's `killpg` can miss a child
        // being forked, so try a few times to catch one.
        for _ in 0..5 {
            let mut child = Command::new("/bin/sh")
                .args([
                    "-c",
                    "trap '' HUP; while :; do sleep 30 & sleep 0.002; done",
                ])
                .process_group(0)
                .spawn()
                .unwrap();
            let group = Pid::from_raw(child.id() as i32);
            thread::sleep(Duration::from_millis(20));
            terminate(&mut child, &Mutex::new(Some(group.as_raw())));
            // Killed processes linger as zombies until their new parent reaps them.
            let deadline = Instant::now() + Duration::from_secs(2);
            while killpg(group, None) != Err(Errno::ESRCH) {
                assert!(Instant::now() < deadline, "a process survived");
                thread::sleep(Duration::from_millis(10));
            }
        }
    }

    fn idle_publisher(now: Instant) -> Publisher {
        Publisher {
            builder: GridBuilder::new().unwrap(),
            slot: Arc::default(),
            waker: Arc::new(|| {}),
            generation: 0,
            next_frame: now,
            redraw: RedrawSettle::default(),
            hold_started: None,
            presentation: Presentation::default(),
            next_blink: None,
            visibility: Visibility::Shown,
            failing: false,
        }
    }
    #[test]
    fn duplicate_prompt_marks_give_one_stop_per_prompt() {
        let mut terminal = new_terminal(20, 3).unwrap();
        for command in 0..3 {
            terminal.vt_write(
                format!(
                    "\x1b]133;A\x07\x1b]133;A\x07$ \x1b]133;B\x07c{command}\r\n\
                     \x1b]133;C\x07out\r\n\x1b]133;D;0\x07\x1b]133;D;0\x07"
                )
                .as_bytes(),
            );
        }
        terminal.vt_write(b"\x1b]133;A\x07$ ");
        let offset = |terminal: &mut Terminal<'_>, delta| {
            terminal
                .scroll_viewport(ScrollViewport::DeltaPrompt(delta))
                .unwrap();
            terminal.scrollbar().unwrap().offset
        };
        // Each command takes two rows, so prompts sit on rows 0, 2, 4 and 6 and the view starts at 4.
        assert_eq!(offset(&mut terminal, -1), 2);
        assert_eq!(offset(&mut terminal, -1), 0);
        assert_eq!(offset(&mut terminal, -1), 0);
        assert_eq!(offset(&mut terminal, 1), 2);
    }
    #[test]
    fn a_hidden_dirty_publisher_sleeps() {
        let now = Instant::now();
        let mut publisher = idle_publisher(now);
        publisher.next_blink = Some(now);
        publisher.visibility = Visibility::Hidden;
        assert!(publisher.deadline(true, now) > now + Duration::from_secs(60));
        assert!(!publisher.tick_blink(now));
    }
    #[test]
    fn the_first_resize_applies_at_once() {
        let now = Instant::now();
        let mut debounce = ResizeDebounce::default();
        debounce.request(TEST_SURFACE, now, true);
        assert_eq!(debounce.take_due(now), Some(TEST_SURFACE));
        assert_eq!(debounce.due, None);
    }
    #[test]
    fn a_burst_of_resizes_applies_once_it_settles() {
        let now = Instant::now();
        let mut debounce = ResizeDebounce::default();
        debounce.request(TEST_SURFACE, now, true);
        debounce.take_due(now);
        let mut at = now;
        for cols in 21..40 {
            at += FRAME;
            debounce.request(
                Surface {
                    cols,
                    ..TEST_SURFACE
                },
                at,
                true,
            );
            assert_eq!(debounce.take_due(at), None);
        }
        assert_eq!(debounce.due, Some(at + RESIZE_SETTLE));
        assert_eq!(debounce.take_due(at + RESIZE_SETTLE - FRAME), None);
        let settled = debounce.take_due(at + RESIZE_SETTLE);
        assert_eq!(
            settled,
            Some(Surface {
                cols: 39,
                ..TEST_SURFACE
            })
        );
        assert_eq!(debounce.due, None);
    }
    #[test]
    fn a_background_resize_settles_later_unless_shown() {
        let now = Instant::now();
        let mut debounce = ResizeDebounce::default();
        debounce.request(TEST_SURFACE, now, false);
        debounce.take_due(now);
        let wider = Surface {
            cols: 30,
            ..TEST_SURFACE
        };
        debounce.request(wider, now, false);
        assert_eq!(debounce.due, Some(now + BACKGROUND_RESIZE_SETTLE));
        assert_eq!(debounce.take_due(now + RESIZE_SETTLE), None);
        debounce.hurry(now + RESIZE_SETTLE);
        assert_eq!(debounce.take_due(now + RESIZE_SETTLE), Some(wider));
        debounce.hurry(now + RESIZE_SETTLE);
        assert_eq!(debounce.due, None);
    }

    #[test]
    fn a_change_of_scale_alone_applies_at_once() {
        let now = Instant::now();
        let mut debounce = ResizeDebounce::default();
        debounce.request(TEST_SURFACE, now, true);
        debounce.take_due(now);
        let rescaled = Surface {
            metrics: Metrics {
                scale: 2.0,
                ..TEST_SURFACE.metrics
            },
            ..TEST_SURFACE
        };
        debounce.request(rescaled, now, true);
        assert_eq!(debounce.take_due(now), Some(rescaled));
    }
    #[test]
    fn only_the_first_failure_of_a_streak_is_logged() {
        let mut publisher = idle_publisher(Instant::now());
        let logged: Vec<bool> = [true, true, false, true, true]
            .into_iter()
            .map(|failed| publisher.note_publish(failed))
            .collect();
        assert_eq!(logged, [true, false, false, true, false]);
    }
    #[test]
    fn a_publish_succeeds_even_with_nothing_new_to_show() {
        let mut publisher = idle_publisher(Instant::now());
        let terminal = new_terminal(10, 2).unwrap();
        assert!(publisher.publish_logged(&terminal));
        assert!(publisher.publish_logged(&terminal));
        assert_eq!(publisher.generation, 1);
    }
    #[test]
    fn only_a_published_grid_delays_the_next() {
        let mut publisher = idle_publisher(Instant::now());
        let terminal = new_terminal(10, 2).unwrap();
        let started = Instant::now();
        publisher.publish(&terminal).unwrap();
        assert!(publisher.next_frame >= started + FRAME);
        publisher.publish(&terminal).unwrap();
        assert!(publisher.next_frame <= Instant::now());
    }
    #[test]
    fn a_redraw_after_a_resize_shows_once_its_output_pauses() {
        let resized = Instant::now();
        let mut publisher = idle_publisher(resized);
        publisher.redraw.resized(resized);
        let first = resized + Duration::from_millis(10);
        publisher.redraw.output(first);
        let rest = first + Duration::from_millis(1);
        publisher.redraw.output(rest);
        assert_eq!(publisher.deadline(true, rest), rest + REDRAW_GAP);
        publisher.publish(&new_terminal(10, 2).unwrap()).unwrap();
        assert_eq!(publisher.frame_due(), publisher.next_frame);
    }
    #[test]
    fn a_flood_after_a_resize_still_shows() {
        let resized = Instant::now();
        let mut publisher = idle_publisher(resized);
        publisher.redraw.resized(resized);
        for millisecond in 0..100 {
            publisher
                .redraw
                .output(resized + Duration::from_millis(millisecond));
        }
        assert_eq!(publisher.frame_due(), resized + REDRAW_LIMIT);
    }
    #[test]
    fn output_long_after_a_resize_shows_at_once() {
        let resized = Instant::now();
        let mut publisher = idle_publisher(resized);
        publisher.redraw.resized(resized);
        publisher.redraw.output(resized + REDRAW_WINDOW);
        assert_eq!(publisher.frame_due(), resized);
    }
    #[test]
    fn a_held_frame_sleeps_until_the_hold_deadline() {
        let now = Instant::now();
        let publisher = Publisher {
            hold_started: Some(now),
            ..idle_publisher(now)
        };
        assert_eq!(publisher.deadline(true, now), now + HOLD_TIMEOUT);
    }
    #[test]
    fn an_idle_actor_wakes_for_the_next_blink() {
        let now = Instant::now();
        let publisher = Publisher {
            next_blink: Some(now + BLINK),
            ..idle_publisher(now)
        };
        assert_eq!(publisher.deadline(false, now), now + BLINK);
    }
    #[test]
    fn a_blink_tick_toggles_only_once_due() {
        let now = Instant::now();
        let mut publisher = Publisher {
            next_blink: Some(now + BLINK),
            ..idle_publisher(now)
        };
        assert!(!publisher.tick_blink(now));
        assert!(publisher.tick_blink(now + BLINK));
        assert!(!publisher.presentation.cursor_on);
    }
    #[test]
    fn typing_turns_a_blinking_cursor_back_on() {
        let now = Instant::now();
        let mut publisher = Publisher {
            presentation: Presentation {
                cursor_on: false,
                ..Presentation::default()
            },
            next_blink: Some(now),
            ..idle_publisher(now)
        };
        publisher.restart_blink(now);
        assert!(publisher.presentation.cursor_on);
        assert_eq!(publisher.next_blink, Some(now + BLINK));
    }
    #[test]
    fn the_blink_off_phase_hides_only_a_blinking_cursor() {
        let off = Presentation {
            cursor_on: false,
            ..Presentation::default()
        };
        let mut builder = GridBuilder::new().unwrap();
        let mut terminal = new_terminal(10, 2).unwrap();
        terminal.vt_write(b"\x1b[2 q");
        assert!(
            builder
                .build(&terminal, 1, off)
                .unwrap()
                .unwrap()
                .cursor
                .is_some()
        );
        terminal.vt_write(b"\x1b[1 q");
        assert!(
            builder
                .build(&terminal, 2, off)
                .unwrap()
                .unwrap()
                .cursor
                .is_none()
        );
    }
    #[test]
    fn echo_off_with_line_editing_is_a_password_prompt() {
        use nix::sys::termios::{SetArg, tcsetattr};
        let pty = benches_platform::open_pty(80, 24).unwrap();
        assert!(!password_prompt(&pty.primary));
        let mut termios = tcgetattr(&pty.replica).unwrap();
        termios.local_flags.remove(LocalFlags::ECHO);
        tcsetattr(&pty.replica, SetArg::TCSANOW, &termios).unwrap();
        assert!(password_prompt(&pty.primary));
        termios.local_flags.remove(LocalFlags::ICANON);
        tcsetattr(&pty.replica, SetArg::TCSANOW, &termios).unwrap();
        assert!(!password_prompt(&pty.primary));
    }
    #[test]
    fn focus_is_reported_only_when_the_program_asked() {
        let mut terminal = new_terminal(10, 2).unwrap();
        assert_eq!(focus_report(&terminal, true).unwrap(), None);
        terminal.vt_write(b"\x1b[?1004h");
        assert_eq!(focus_report(&terminal, true).unwrap().unwrap(), b"\x1b[I");
        assert_eq!(focus_report(&terminal, false).unwrap().unwrap(), b"\x1b[O");
    }
    #[test]
    fn titles_wait_a_frame_between_sends_and_while_hidden() {
        let now = Instant::now();
        let mut titles = Titles {
            sent: String::new(),
            next: now,
        };
        assert_eq!(titles.send(b"one", now).as_deref(), Some("one"));
        assert_eq!(titles.due(Visibility::Listed), Some(now + FRAME));
        assert_eq!(titles.send(b"one", now + FRAME), None);
        assert_eq!(titles.due(Visibility::Hidden), None);
    }
}
