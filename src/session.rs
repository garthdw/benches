use std::fs::File;
use std::io::{ErrorKind, Read, Write};
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Result;
use crossbeam_channel::{Receiver, Sender, bounded, unbounded};
use libghostty_vt::{key, mouse};
use nix::errno::Errno;
use nix::fcntl::{FcntlArg, OFlag, fcntl};
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::sys::select::{FdSet, select};
use nix::sys::signal::{SigHandler, Signal, signal};
use nix::sys::time::{TimeVal, TimeValLike};
use rune::Waker;

use benches_core::LogErr;
use benches_core::actor::{Actor, store, terminate};
use benches_core::clipboard::ClipboardRequest;
use benches_core::config::Config;
use benches_core::grid::{Grid, Surface, bundled_terminfo, terminfo_name};
use benches_core::process::{inspect, shell_directory};
use benches_core::protocol::{Event, Msg, Scroll, Visibility};
use benches_core::terminal_input::{
    Hover, KeyInput, LINK_MODS, LinkPreview, PointerInput, PointerPhase, WheelInput,
};
use benches_platform::{
    FALLBACK_LOCALE, foreground_process_group, open_pty, process_name, system_locale,
};

/// The latest Ghostty release in the source that libghostty-vt is built from, whose own version
/// counts separately. Programs turn on features by it, such as Claude Code its progress reports.
const GHOSTTY_VERSION: &str = "1.4.0";
const BATCH_GAP: Duration = Duration::from_micros(50);
const BATCH_LIMIT: Duration = Duration::from_millis(1);
/// How many times a batch retries an empty read before sleeping for `BATCH_GAP`. A program
/// flooding the PTY refills it within microseconds, and sleeping through each refill would drain
/// it in step with the program, about 1 KB per wakeup.
const BATCH_SPINS: usize = 16;
/// The most that one read of a macOS PTY returns, which only a writer filling the PTY produces.
const FULL_READ: usize = 1024;

/// Reads from the non-blocking `reader`, waiting for the first output. macOS hands PTY output over
/// about 1 KB at a time, so after a full read, waiting up to `gap` for the next piece, for at most
/// `limit`, keeps the actor from waking for every kilobyte of a flood. A shorter first read, such
/// as an echoed key, goes straight to the actor.
fn read_batch(
    reader: &mut File,
    buffer: &mut [u8],
    gap: Duration,
    limit: Duration,
) -> std::io::Result<usize> {
    let mut length = loop {
        match reader.read(buffer) {
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                wait_until_ready(reader, PollFlags::POLLIN)?;
            }
            result => break result?,
        }
    };
    let deadline = Instant::now() + limit;
    let mut spins = 0;
    while length >= FULL_READ && length < buffer.len() && Instant::now() < deadline {
        match reader.read(&mut buffer[length..]) {
            Ok(read @ 1..) => {
                length += read;
                spins = 0;
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock && spins < BATCH_SPINS => {
                spins += 1;
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock && readable(reader, gap) => {
                spins = 0;
            }
            // Ending the batch here leaves the next read to report the end or the error.
            _ => break,
        }
    }
    Ok(length)
}

fn readable(reader: &File, wait: Duration) -> bool {
    let fd = reader.as_raw_fd();
    // `FdSet::insert` panics past `FD_SETSIZE`; such a descriptor just reads unbatched.
    if usize::try_from(fd).is_ok_and(|fd| fd >= libc::FD_SETSIZE) {
        return false;
    }
    let mut fds = FdSet::new();
    fds.insert(reader.as_fd());
    let mut timeout = TimeVal::microseconds(i64::try_from(wait.as_micros()).unwrap_or(i64::MAX));
    // Given no `nfds`, nix tests every bit of `FD_SETSIZE` for the highest descriptor.
    select(fd + 1, &mut fds, None, None, &mut timeout).is_ok_and(|ready| ready > 0)
}

/// Blocks until `fd` is ready for `events`, or a signal interrupts the wait.
fn wait_until_ready(fd: &impl AsFd, events: PollFlags) -> std::io::Result<()> {
    match poll(&mut [PollFd::new(fd.as_fd(), events)], PollTimeout::NONE) {
        Ok(_) | Err(Errno::EINTR) => Ok(()),
        Err(errno) => Err(errno.into()),
    }
}

/// Lets a batch retry empty reads without sleeping. The flag belongs to the open file, so every
/// clone of the descriptor shares it.
fn set_nonblocking(fd: &impl AsFd) -> std::io::Result<()> {
    let flags = OFlag::from_bits_retain(fcntl(fd, FcntlArg::F_GETFL)?);
    fcntl(fd, FcntlArg::F_SETFL(flags | OFlag::O_NONBLOCK))?;
    Ok(())
}

/// Writes all of `bytes` to the non-blocking `writer`, waiting while the PTY's input is full.
fn write_waiting(writer: &mut File, mut bytes: &[u8]) -> std::io::Result<()> {
    while !bytes.is_empty() {
        match writer.write(bytes) {
            Ok(0) => return Err(ErrorKind::WriteZero.into()),
            Ok(written) => bytes = &bytes[written..],
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                wait_until_ready(writer, PollFlags::POLLOUT)?;
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// A waker whose target can change, so a session keeps waking the window that shows it after a move.
#[derive(Clone)]
pub struct Retarget(Arc<Mutex<Waker>>);

impl Retarget {
    pub fn new(waker: Waker) -> Self {
        Self(Arc::new(Mutex::new(waker)))
    }

    pub fn set(&self, waker: Waker) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = waker;
    }

    pub fn waker(&self) -> Waker {
        let target = self.clone();
        Arc::new(move || {
            let waker = target
                .0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            waker();
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Attention {
    #[default]
    None,
    /// A bell or desktop notification (OSC 9 or 777).
    Alert,
}

/// Apps launched from Finder get no locale, which leaves children in the C locale and mangles
/// UTF-8, so give them the user's macOS locale (`system`, such as `en_GB@rg=zazzzz`) in UTF-8.
fn missing_locale(
    var: impl Fn(&str) -> Option<std::ffi::OsString>,
    system: impl FnOnce() -> Option<String>,
) -> Option<String> {
    let has_locale = ["LANG", "LC_ALL", "LC_CTYPE"]
        .into_iter()
        .any(|name| var(name).is_some_and(|value| !value.is_empty()));
    if has_locale {
        return None;
    }
    let candidate = system()
        .as_deref()
        .and_then(|identifier| identifier.split('@').next())
        .map(|language| format!("{language}.UTF-8"))
        .filter(|candidate| locale_exists(candidate));
    Some(candidate.unwrap_or_else(|| FALLBACK_LOCALE.to_owned()))
}

fn locale_exists(name: &str) -> bool {
    let Ok(name) = std::ffi::CString::new(name) else {
        return false;
    };
    // SAFETY: `name` is a valid C string; a returned locale is freed at once.
    unsafe {
        let locale = libc::newlocale(libc::LC_CTYPE_MASK, name.as_ptr(), std::ptr::null_mut());
        if locale.is_null() {
            return false;
        }
        libc::freelocale(locale);
    }
    true
}

/// A process on a PTY. Its `Terminal` lives on an actor thread, as libghostty types are `!Send`.
pub struct Session {
    id: u64,
    /// Cleared by the actor before it reaps the process, after which the pid may be reused.
    pid: Arc<Mutex<Option<i32>>>,
    commands: Option<Sender<Msg>>,
    grid: Arc<Mutex<Arc<Grid>>>,
    /// Set by the actor when an alert arrives while not shown; cleared when it is shown.
    alerted: Arc<AtomicBool>,
    hover: Arc<AtomicU8>,
    pointer_shape: Arc<Mutex<Option<mouse::Shape>>>,
    link_preview: Arc<Mutex<Option<LinkPreview>>>,
    /// The directory the shell last reported with OSC 7, which is right inside ssh or a subshell.
    reported_cwd: Arc<Mutex<Option<PathBuf>>>,
    events: Receiver<Event>,
    sent_surface: std::cell::Cell<Option<Surface>>,
    /// Modifiers waiting for `place_pointer`.
    unplaced_mods: std::cell::Cell<Option<key::Mods>>,
    visibility: std::cell::Cell<Visibility>,
    /// Starts as the actor does.
    focused: std::cell::Cell<bool>,
    /// Disconnects once the actor has ended the process, after the session is dropped.
    finished: Receiver<()>,
}

impl Session {
    /// Runs `command`, or the shell, in `cwd`, with the theme for a `dark` or light appearance.
    pub fn spawn(
        command: Option<&str>,
        cwd: &Path,
        config: &Config,
        dark: bool,
        waker: Waker,
    ) -> Result<Self> {
        let (cols, rows) = (80, 24);
        let pty = open_pty(cols, rows)?;

        let mut process = Command::new(&config.shell);
        process.args(["-l", "-i"]);
        if let Some(command) = command {
            process.arg("-c").arg(command);
        }
        let terminfo = std::env::current_exe()
            .ok()
            .and_then(|exe| bundled_terminfo(&exe));
        if let Some(dir) = &terminfo {
            process.env("TERMINFO", dir);
        }
        process
            .current_dir(cwd)
            .env("TERM", terminfo_name(terminfo.as_deref()))
            .env("COLORTERM", "truecolor")
            .env("TERM_PROGRAM", &config.term_program)
            // Another terminal's, if Benches was started from one.
            .env_remove("TERM_PROGRAM_VERSION")
            // Tells programs that the terminal can resume them, which Benches can't.
            .env_remove("OSC7577_TOKEN")
            .env("SHELL", &config.shell)
            .stdin(Stdio::from(pty.replica));
        if config.term_program == "ghostty" {
            process.env("TERM_PROGRAM_VERSION", GHOSTTY_VERSION);
        }
        if let Some(locale) = missing_locale(|name| std::env::var_os(name), system_locale) {
            process.env("LANG", locale);
        }
        let descriptors = descriptor_limit();
        // SAFETY: only async-signal-safe calls run between fork and exec.
        unsafe {
            process.pre_exec(move || {
                // An ignored signal stays ignored through exec, so when Benches is started as a
                // script's background job, which ignores SIGINT, nothing in its tabs could be
                // interrupted.
                for ignorable in Signal::iterator()
                    .filter(|signal| ![Signal::SIGKILL, Signal::SIGSTOP].contains(signal))
                {
                    signal(ignorable, SigHandler::SigDfl)?;
                }
                if libc::login_tty(0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                close_inherited_descriptors_on_exec(descriptors);
                Ok(())
            });
        }
        set_nonblocking(&pty.primary)?;
        // Cloned before spawning so a failure can't leave a started child unreaped.
        let mut reader = File::from(pty.primary.try_clone()?);
        let mut writer = File::from(pty.primary.try_clone()?);
        let child = process.spawn()?;
        let pid = Arc::new(Mutex::new(Some(child.id() as i32)));

        let (output_tx, output_rx) = bounded(64);
        thread::spawn(move || {
            let mut buffer = [0; 64 * 1024];
            while let Ok(length @ 1..) =
                read_batch(&mut reader, &mut buffer, BATCH_GAP, BATCH_LIMIT)
            {
                if output_tx.send(buffer[..length].to_vec()).is_err() {
                    break;
                }
            }
        });
        let (input_tx, input_rx) = unbounded::<Vec<u8>>();
        thread::spawn(move || {
            for bytes in input_rx {
                if write_waiting(&mut writer, &bytes).is_err() {
                    break;
                }
            }
        });

        let (commands, commands_rx) = unbounded();
        let grid = Arc::new(Mutex::new(Arc::new(Grid::default())));
        let alerted = Arc::new(AtomicBool::new(false));
        let hover = Arc::new(AtomicU8::new(Hover::Text as u8));
        let pointer_shape = Arc::default();
        let link_preview = Arc::default();
        let reported_cwd = Arc::new(Mutex::new(None));
        let (events_tx, events) = unbounded();
        let (finished_tx, finished) = bounded::<()>(0);
        let mut actor = Actor {
            cols,
            rows,
            output: output_rx,
            commands: commands_rx,
            input: input_tx,
            child,
            pid: pid.clone(),
            master: pty.primary,
            slot: grid.clone(),
            alerted: alerted.clone(),
            hover: hover.clone(),
            pointer_shape: Arc::clone(&pointer_shape),
            link_preview: Arc::clone(&link_preview),
            reported_cwd: reported_cwd.clone(),
            events: events_tx,
            waker,
            settings: config.terminal(dark),
        };
        thread::spawn(move || {
            if let Err(error) = actor.run() {
                store(
                    &actor.slot,
                    Grid::message(&format!("terminal failed: {error:#}")),
                );
                (actor.waker)();
            }
            terminate(&mut actor.child, &actor.pid);
            drop(finished_tx);
        });
        Ok(Self {
            id: next_id(),
            pid,
            commands: Some(commands),
            grid,
            alerted,
            hover,
            pointer_shape,
            link_preview,
            reported_cwd,
            events,
            sent_surface: std::cell::Cell::new(None),
            unplaced_mods: std::cell::Cell::new(None),
            visibility: std::cell::Cell::new(Visibility::Shown),
            focused: std::cell::Cell::new(true),
            finished,
        })
    }

    /// A session with no process, showing `grid`. Input and resizes go nowhere.
    pub fn fixture(grid: Grid) -> Self {
        Self {
            id: next_id(),
            pid: Arc::default(),
            commands: None,
            grid: Arc::new(Mutex::new(Arc::new(grid))),
            alerted: Arc::default(),
            hover: Arc::default(),
            pointer_shape: Arc::default(),
            link_preview: Arc::default(),
            reported_cwd: Arc::default(),
            events: unbounded().1,
            sent_surface: std::cell::Cell::new(None),
            unplaced_mods: std::cell::Cell::new(None),
            visibility: std::cell::Cell::new(Visibility::Shown),
            focused: std::cell::Cell::new(true),
            finished: bounded(0).1,
        }
    }

    #[cfg(test)]
    pub fn publish_fixture(&self, grid: Grid) {
        store(&self.grid, grid);
    }

    #[cfg(test)]
    pub fn set_hover(&self, hover: Hover) {
        self.hover.store(hover as u8, Ordering::Release);
    }

    pub fn set_link_preview(&self, preview: Option<LinkPreview>) {
        *(self.link_preview.lock()).unwrap_or_else(PoisonError::into_inner) = preview;
    }

    pub fn cwd(&self) -> Option<PathBuf> {
        shell_directory(&self.reported_cwd, &self.pid)
    }

    /// The process group of a program other than the shell that holds the terminal's foreground.
    fn foreground_program(&self) -> Option<i32> {
        inspect(&self.pid, |pid| {
            foreground_process_group(pid).filter(|&group| group != pid)
        })
    }

    pub fn busy(&self) -> bool {
        self.foreground_program().is_some()
    }

    /// The program `busy` found, unless it has left its group to the rest of a pipeline.
    pub fn program_name(&self) -> Option<String> {
        self.foreground_program().and_then(process_name)
    }

    pub fn finished(&self) -> Receiver<()> {
        self.finished.clone()
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn grid(&self) -> Arc<Grid> {
        self.grid
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn key(&self, key: KeyInput) {
        self.send(Msg::Key(key));
    }

    pub fn focus(&self, focused: bool) {
        if self.focused.replace(focused) != focused {
            self.send(Msg::Focus(focused));
        }
    }

    pub fn pointer(&self, input: PointerInput) {
        self.unplaced_mods.set(None);
        self.send(Msg::Pointer(input));
    }

    /// Finds the link under a still pointer, once, after `modifiers` held the link modifier back.
    pub fn place_pointer(&self, x: f32, y: f32) {
        if let Some(mods) = self.unplaced_mods.take() {
            self.pointer(PointerInput {
                phase: PointerPhase::Move,
                button: None,
                x,
                y,
                mods,
                focuses: false,
            });
        }
    }

    pub fn wheel(&self, input: WheelInput) {
        self.send(Msg::Wheel(input));
    }

    /// `y` is in points from the top of the terminal surface.
    pub fn drag_scrollbar(&self, phase: PointerPhase, y: f32) {
        self.send(Msg::Scrollbar { phase, y });
    }

    /// What the pointer over the terminal would do, which picks its cursor.
    pub fn hover(&self) -> Hover {
        match self.hover.load(Ordering::Acquire) {
            value if value == Hover::Link as u8 => Hover::Link,
            value if value == Hover::Report as u8 => Hover::Report,
            _ => Hover::Text,
        }
    }

    /// The shape the program picked for the pointer, for when it isn't over a link.
    pub fn pointer_shape(&self) -> Option<mouse::Shape> {
        *(self.pointer_shape.lock()).unwrap_or_else(PoisonError::into_inner)
    }

    /// Where the link that `hover` found goes.
    pub fn link_preview(&self) -> Option<LinkPreview> {
        self.link_preview
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn modifiers(&self, mods: key::Mods) {
        // Pointer moves over plain text go unsent, so the actor's position may be out of date.
        let unplaced = self.hover() == Hover::Text && mods.contains(LINK_MODS);
        self.unplaced_mods.set(unplaced.then_some(mods));
        self.send(Msg::Modifiers(if unplaced {
            mods.difference(LINK_MODS)
        } else {
            mods
        }));
    }

    pub fn hover_scrollbar(&self, hovered: bool) {
        self.send(Msg::ScrollbarHover(hovered));
    }

    pub fn scroll(&self, scroll: Scroll) {
        self.send(Msg::Scroll(scroll));
    }

    pub fn clear(&self) {
        self.send(Msg::Clear);
    }

    pub fn select_all(&self) {
        self.send(Msg::SelectAll);
    }

    pub fn select_last_output(&self) {
        self.send(Msg::SelectLastOutput);
    }

    /// Applies the theme, clipboard access and command-finish threshold of a reloaded config, or
    /// the theme for a changed appearance.
    pub fn configure(&self, config: &Config, dark: bool) {
        self.send(Msg::Configure(config.terminal(dark)));
    }

    pub fn copy(&self) {
        self.send(Msg::Copy);
    }

    /// Holds keys back until `paste` brings the text, or for half a second.
    pub fn expect_paste(&self) {
        self.send(Msg::ExpectPaste);
    }

    pub fn paste(&self, text: String, allow_unsafe: bool) {
        self.send(Msg::Paste { text, allow_unsafe });
    }

    pub fn search(&self, query: String) {
        self.send(Msg::Search(query));
    }

    pub fn search_step(&self, older: bool) {
        self.send(Msg::SearchStep { older });
    }

    pub fn clipboard_reply(&self, read: ClipboardRequest, text: Option<String>) {
        self.send(Msg::ClipboardReply { read, text });
    }

    /// Ends the process but keeps its last screen.
    pub fn stop(&self) {
        self.send(Msg::Stop);
    }

    pub fn next_event(&self) -> Option<Event> {
        self.events.try_recv().ok()
    }

    /// Sends `surface` unless it was the last one sent, so every tab can be sized each frame.
    pub fn resize(&self, surface: Surface) {
        if self.sent_surface.replace(Some(surface)) != Some(surface) {
            self.send(Msg::Resize(surface));
        }
    }

    /// A session that isn't shown keeps running but stops publishing grids. Sessions start shown.
    pub fn set_visibility(&self, visibility: Visibility) {
        if self.visibility.replace(visibility) != visibility {
            self.send(Msg::Visibility(visibility));
        }
    }

    /// A shown session has been seen, so it reads as none.
    pub fn attention(&self) -> Attention {
        if self.visibility.get() != Visibility::Shown && self.alerted.load(Ordering::Acquire) {
            Attention::Alert
        } else {
            Attention::None
        }
    }

    /// For fixtures, which have no actor to raise it.
    pub fn alert(&self) {
        self.alerted.store(true, Ordering::Release);
    }

    pub fn visibility(&self) -> Visibility {
        self.visibility.get()
    }

    #[cfg(test)]
    pub fn focused(&self) -> bool {
        self.focused.get()
    }

    fn send(&self, message: Msg) {
        if let Some(commands) = &self.commands {
            commands.send(message).log_err("send to session");
        }
    }
}

fn next_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Makes every descriptor above stderr close on exec, in a forked child. Another thread can have
/// one open without the flag, such as a pipe std makes on macOS with `pipe` and then `fcntl`,
/// which the shell would otherwise hold for the tab's lifetime. They're marked rather than
/// closed, as std reports a failed exec through one. `limit` comes from `descriptor_limit`, read
/// before the fork. Only async-signal-safe calls.
fn close_inherited_descriptors_on_exec(limit: libc::c_int) {
    #[cfg(target_os = "linux")]
    // SAFETY: `close_range` only changes descriptor flags.
    if unsafe { libc::close_range(3, libc::c_uint::MAX, libc::CLOSE_RANGE_CLOEXEC as _) } == 0 {
        return;
    }
    for descriptor in 3..limit {
        // SAFETY: setting a descriptor's flags touches nothing else, and fails harmlessly for one
        // that isn't open.
        unsafe { libc::fcntl(descriptor, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
}

/// One past the highest descriptor this process can open, capped to stay enough for any
/// descriptor Benches opens without a loop of millions under a huge limit.
fn descriptor_limit() -> libc::c_int {
    const MOST: libc::rlim_t = 1 << 16;
    let mut limit = libc::rlimit {
        rlim_cur: MOST,
        rlim_max: MOST,
    };
    // SAFETY: `getrlimit` writes one `rlimit`.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } < 0 {
        Err::<(), _>(std::io::Error::last_os_error()).log_err("read the descriptor limit");
        return MOST as libc::c_int;
    }
    limit.rlim_cur.min(MOST) as libc::c_int
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::default_config;
    use crate::test_support::{installed, wait_until};
    use benches_core::config::{Theme, Themes};
    use benches_core::grid::{FRAME, GridBuilder, Presentation, Scrollbar, new_terminal};
    use benches_core::protocol::{ProgramState, Progress, ProgressKind};
    use benches_core::terminal_input::TerminalInput;
    use benches_core::test_support::{TEST_SURFACE, pointer_at, wheel_by};
    use libghostty_vt::color::Rgb;
    use libghostty_vt::style::Underline;
    use libghostty_vt::terminal::CursorStyle;
    use nix::errno::Errno;
    use nix::unistd::Pid;
    use std::process::ExitStatus;
    use std::time::Duration;

    fn spawn_shell() -> Session {
        spawn_ready(&default_config())
    }

    /// Returns once the shell has run a command and prompted again, so what a test types follows
    /// a prompt as a user's would: a login profile can print before the first prompt, and a
    /// shell without line editing, such as dash, prints its prompt after any type-ahead the
    /// terminal echoed. The command's output differs from its echo, which can't match it.
    fn spawn_ready(config: &Config) -> Session {
        let session =
            Session::spawn(None, Path::new("/tmp"), config, true, Arc::new(|| {})).unwrap();
        type_line(&session, "printf 'benches-%s\\n' ready");
        wait_until(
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

    /// The primary, non-blocking as a session's is, and the replica.
    fn nonblocking_pty() -> (File, File) {
        let pty = open_pty(80, 24).unwrap();
        set_nonblocking(&pty.primary).unwrap();
        (File::from(pty.primary), File::from(pty.replica))
    }

    #[test]
    fn a_flood_arrives_in_one_batch() {
        let (mut primary, mut replica) = nonblocking_pty();
        // Fills the PTY, as a flood does, so the first read is a full one.
        replica.write_all(&[b'x'; FULL_READ]).unwrap();
        let writer = thread::spawn(move || {
            for _ in 0..3 {
                replica.write_all(&[b'x'; FULL_READ]).unwrap();
            }
            replica
        });
        let mut buffer = [0; 64 * 1024];
        let length = read_batch(
            &mut primary,
            &mut buffer,
            Duration::from_millis(500),
            Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(length, 4 * FULL_READ);
        writer.join().unwrap();
    }

    #[test]
    fn a_short_output_arrives_without_waiting_for_more() {
        let (mut primary, mut replica) = nonblocking_pty();
        replica.write_all(b"x").unwrap();
        let writer = thread::spawn(move || {
            thread::sleep(Duration::from_millis(30));
            replica.write_all(b"y").unwrap();
            replica
        });
        let mut buffer = [0; 64 * 1024];
        let started = Instant::now();
        let length = read_batch(
            &mut primary,
            &mut buffer,
            Duration::from_millis(500),
            Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(&buffer[..length], b"x");
        assert!(started.elapsed() < Duration::from_millis(30));
        writer.join().unwrap();
    }

    #[test]
    fn a_batch_waits_for_output_that_comes_later() {
        let (mut primary, mut replica) = nonblocking_pty();
        let writer = thread::spawn(move || {
            thread::sleep(Duration::from_millis(50));
            replica.write_all(b"late").unwrap();
            replica
        });
        let mut buffer = [0; 64 * 1024];
        let length = read_batch(&mut primary, &mut buffer, BATCH_GAP, BATCH_LIMIT).unwrap();
        assert_eq!(&buffer[..length], b"late");
        writer.join().unwrap();
    }

    #[test]
    fn input_larger_than_the_pty_waits_for_the_program_to_read_it() {
        let (mut primary, mut replica) = nonblocking_pty();
        let mut termios = nix::sys::termios::tcgetattr(&replica).unwrap();
        nix::sys::termios::cfmakeraw(&mut termios);
        nix::sys::termios::tcsetattr(&replica, nix::sys::termios::SetArg::TCSANOW, &termios)
            .unwrap();
        let input = vec![b'x'; 256 * 1024];
        let program = thread::spawn(move || {
            thread::sleep(Duration::from_millis(50));
            let mut read = vec![0; 256 * 1024];
            replica.read_exact(&mut read).unwrap();
            read
        });
        write_waiting(&mut primary, &input).unwrap();
        assert!(program.join().unwrap() == input);
    }

    fn type_line(session: &Session, line: &str) {
        for character in line.chars() {
            session.key(crate::input::map_text(
                &character.to_string(),
                rune::Mods::default(),
                None,
                None,
            ));
        }
        session.key(
            crate::input::map_key(
                &rune::KeyEvent {
                    key: rune::Key::Enter,
                    mods: rune::Mods::default(),
                },
                None,
                None,
            )
            .unwrap(),
        );
    }

    fn wait_for_line(session: &Session, want: &str) {
        wait_until(
            Duration::from_secs(15),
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

    fn wait_for_busy(session: &Session, busy: bool) {
        wait_until(
            Duration::from_secs(15),
            || format!("never {}", if busy { "busy" } else { "idle" }),
            || (session.busy() == busy).then_some(()),
        );
    }

    #[test]
    fn a_paste_reaches_a_real_shell() {
        let session = spawn_shell();
        session.paste("echo pasted-ok".to_owned(), false);
        type_line(&session, "");
        wait_for_line(&session, "pasted-ok");
    }

    #[test]
    fn a_paste_that_never_arrives_lets_keys_through() {
        let session = spawn_shell();
        session.expect_paste();
        type_line(&session, "echo typed-ok");
        wait_for_line(&session, "typed-ok");
    }

    #[test]
    fn a_search_finds_output_in_a_real_shell_and_steps_between_matches() {
        let session = spawn_shell();
        type_line(&session, "printf 'nee%sle\\n' d d d");
        session.search("needle".to_owned());
        wait_until(
            Duration::from_secs(15),
            || "no matches".to_owned(),
            || (session.grid().found.map(|found| found.total) == Some(3)).then_some(()),
        );
        let selected = session.grid().found.and_then(|found| found.selected);
        session.search_step(true);
        wait_until(
            Duration::from_secs(15),
            || "never stepped".to_owned(),
            || (session.grid().found.and_then(|found| found.selected) != selected).then_some(()),
        );
        session.search(String::new());
        wait_until(
            Duration::from_secs(15),
            || "search never ended".to_owned(),
            || session.grid().found.is_none().then_some(()),
        );
    }

    #[test]
    fn a_refused_paste_comes_back_to_the_ui() {
        let session = spawn_shell();
        // Refused either way, as the shell may not have enabled bracketed paste yet.
        let text = "x\n\x1b[201~y";
        session.paste(text.to_owned(), false);
        let refused = wait_until(
            Duration::from_secs(5),
            || "the paste was never refused".to_owned(),
            || match session.next_event() {
                Some(Event::PasteRejected(text)) => Some(text),
                _ => None,
            },
        );
        assert_eq!(refused, text);
    }

    #[test]
    fn a_clipboard_read_is_answered_in_its_own_protocol_once_the_ui_replies() {
        for (read, want) in [
            (r"\\033]52;c;?\\007", "]52;c;aGk="),
            (
                r"\\033]5522;type=read:id=r;dGV4dC9wbGFpbg==\\007",
                "]5522;type=read:status=DATA:id=r:mime=dGV4dC9wbGFpbg==;aGk=",
            ),
        ] {
            // The tty echoes what `cat` is sent, so the reply shows on the grid.
            let session = Session::spawn(
                Some(&format!(r#"sh -c 'printf "{read}"; cat'"#)),
                Path::new("/tmp"),
                &default_config(),
                true,
                Arc::new(|| {}),
            )
            .unwrap();
            let held = wait_until(
                Duration::from_secs(5),
                || format!("{read} never reached the UI"),
                || match session.next_event() {
                    Some(Event::ClipboardRead { read, ask: true }) => Some(read),
                    _ => None,
                },
            );
            session.clipboard_reply(held, Some("hi".to_owned()));
            wait_until(
                Duration::from_secs(5),
                || {
                    format!(
                        "the reply to {read} never reached the program: {:#?}",
                        session.grid().lines()
                    )
                },
                || {
                    let echoed: String = (session.grid().lines().iter())
                        .map(|line| line.trim_end())
                        .collect();
                    echoed.contains(want).then_some(())
                },
            );
        }
    }

    #[test]
    fn pointer_input_before_the_first_resize_is_ignored() {
        let terminal = new_terminal(20, 5).unwrap();
        let mut input = TerminalInput::new().unwrap();
        let bytes = input
            .pointer(&terminal, pointer_at(PointerPhase::Press, 0, 0))
            .unwrap();
        assert!(bytes.is_empty() && !input.selection_changed);
    }

    #[test]
    fn a_burst_of_resizes_ends_at_the_last_size() {
        let session = spawn_shell();
        for cols in 40..60 {
            session.resize(Surface {
                cols,
                ..TEST_SURFACE
            });
        }
        wait_until(
            Duration::from_secs(5),
            || format!("cols: {}", session.grid().cols),
            || (session.grid().cols == 59).then_some(()),
        );
    }

    #[test]
    fn a_settled_resize_publishes_without_output() {
        let session = Session::spawn(
            Some("cat"),
            Path::new("/tmp"),
            &default_config(),
            true,
            Arc::new(|| {}),
        )
        .unwrap();
        session.resize(TEST_SURFACE);
        wait_until(
            Duration::from_secs(5),
            || format!("cols: {}", session.grid().cols),
            || (session.grid().cols == TEST_SURFACE.cols).then_some(()),
        );
        session.resize(Surface {
            cols: 30,
            ..TEST_SURFACE
        });
        wait_until(
            Duration::from_secs(5),
            || format!("cols: {}", session.grid().cols),
            || (session.grid().cols == 30).then_some(()),
        );
    }

    #[test]
    fn a_cursor_style_change_alone_publishes_a_new_grid() {
        let shown = Presentation::default();
        let mut builder = GridBuilder::new().unwrap();
        let mut terminal = new_terminal(10, 2).unwrap();
        builder.build(&terminal, 1, shown).unwrap();
        terminal.vt_write(b"\x1b[6 q");
        let grid = builder.build(&terminal, 2, shown).unwrap().unwrap();
        assert_eq!(grid.cursor_style, CursorStyle::Bar);
    }

    #[test]
    fn a_selection_change_republishes_an_unchanged_terminal() {
        let shown = Presentation::default();
        let mut builder = GridBuilder::new().unwrap();
        let terminal = new_terminal(10, 2).unwrap();
        builder.build(&terminal, 1, shown).unwrap();
        builder.selection_changed();
        assert!(builder.build(&terminal, 2, shown).unwrap().is_some());
    }

    #[test]
    fn a_hidden_cursor_does_not_blink() {
        let grid = Grid::from_vt(b"\x1b[1 q\x1b[?25l", 8, 1).unwrap();
        assert!(!grid.cursor_blinking);
    }

    #[test]
    fn output_after_a_hold_that_never_ends_still_appears() {
        let session = spawn_shell();
        type_line(&session, "printf '\\033[?2026h'; echo held-2; sleep 30");
        wait_for_line(&session, "held-2");
    }

    fn next_title(session: &Session) -> Option<String> {
        std::iter::from_fn(|| session.next_event()).find_map(|event| match event {
            Event::Title(title) => Some(title),
            _ => None,
        })
    }

    #[test]
    fn a_hidden_session_holds_its_title_until_listed() {
        let session = spawn_shell();
        session.set_visibility(Visibility::Hidden);
        type_line(&session, "printf '\\033]2;held-title\\007'; sleep 5");
        thread::sleep(Duration::from_secs(1));
        assert_eq!(next_title(&session), None);
        session.set_visibility(Visibility::Listed);
        wait_until(
            Duration::from_secs(5),
            || "the held title never arrived".to_owned(),
            || next_title(&session).filter(|title| title == "held-title"),
        );
    }

    #[test]
    fn a_hidden_session_publishes_once_shown() {
        let session = spawn_shell();
        session.set_visibility(Visibility::Hidden);
        type_line(&session, "echo hidden-ok");
        thread::sleep(Duration::from_secs(1));
        let lines = session.grid().lines();
        assert!(!lines.iter().any(|line| line.trim_end() == "hidden-ok"));
        session.set_visibility(Visibility::Shown);
        wait_for_line(&session, "hidden-ok");
    }

    fn shell_with_history() -> Session {
        let session = spawn_shell();
        session.resize(TEST_SURFACE);
        type_line(&session, "seq 100");
        wait_for_line(&session, "100");
        session
    }

    #[test]
    fn the_keyboard_scrolls_by_pages_and_to_either_end() {
        let session = spawn_shell();
        session.resize(TEST_SURFACE);
        // `cat` holds back the prompt, which a long hostname wraps onto several rows. The screen's
        // five rows then end with a blank one, so 97 is its first number.
        type_line(&session, "seq 100; cat");
        wait_for_line(&session, "100");
        session.scroll(Scroll::Pages(-1));
        wait_for_line(&session, "92");
        assert_eq!(session.grid().lines()[4].trim_end(), "96");
        session.scroll(Scroll::Pages(1));
        wait_for_line(&session, "100");
        session.scroll(Scroll::Top);
        wait_until(
            Duration::from_secs(5),
            || format!("never at the top: {:#?}", session.grid().lines()),
            || {
                let lines = session.grid().lines();
                let number = |line: &String| line.trim().parse::<u32>().unwrap_or_default();
                (lines.iter().map(number).max() < Some(5)).then_some(())
            },
        );
        session.scroll(Scroll::Bottom);
        wait_for_line(&session, "100");
    }

    #[test]
    fn clearing_leaves_only_the_prompt() {
        let session = shell_with_history();
        type_line(&session, "echo one; sleep 1000");
        wait_for_line(&session, "one");
        session.clear();
        wait_until(
            Duration::from_secs(5),
            || format!("never cleared: {:#?}", session.grid().lines()),
            || {
                let grid = session.grid();
                let blank = grid.lines().iter().all(|line| line.trim().is_empty());
                (blank && grid.scrollbar.is_none()).then_some(())
            },
        );
    }

    /// Fish answers the form feed by scrolling what is above its prompt into the scrollback.
    #[test]
    fn clearing_at_a_fish_prompt_leaves_nothing_to_scroll() {
        let Some(fish) = installed("fish") else {
            return;
        };
        let session = spawn_ready(&Config {
            shell: fish,
            ..default_config()
        });
        session.resize(TEST_SURFACE);
        type_line(&session, "seq 100");
        wait_for_line(&session, "100");
        // Fish must be reading keys again for the terminal to be at a prompt.
        thread::sleep(Duration::from_millis(500));
        session.clear();
        wait_until(
            Duration::from_secs(5),
            || format!("no fresh prompt: {:#?}", session.grid().lines()),
            || {
                let lines = session.grid().lines();
                (lines.iter().all(|line| line.trim_end() != "100")
                    && lines.iter().any(|line| !line.trim().is_empty()))
                .then_some(())
            },
        );
        thread::sleep(Duration::from_millis(500));
        let grid = session.grid();
        assert_eq!(grid.scrollbar, None, "{:#?}", grid.lines());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn selected_text_is_offered_once_the_pointer_lets_go() {
        let session = spawn_shell();
        session.resize(TEST_SURFACE);
        type_line(&session, "clear; echo picked; cat");
        wait_for_line(&session, "picked");
        session.pointer(pointer_at(PointerPhase::Press, 0, 0));
        session.pointer(pointer_at(PointerPhase::Drag, 5, 0));
        session.pointer(pointer_at(PointerPhase::Release, 5, 0));
        let selected = wait_until(
            Duration::from_secs(5),
            || "nothing was selected".to_owned(),
            || match session.next_event() {
                Some(Event::Selected(text)) => Some(text),
                _ => None,
            },
        );
        assert_eq!(selected, "picke");
    }

    #[test]
    fn mouse_tracking_output_changes_the_hover_under_a_still_pointer() {
        let session = spawn_shell();
        session.resize(TEST_SURFACE);
        let wait_for_hover = |want: Hover| {
            wait_until(
                Duration::from_secs(15),
                || format!("hover never became {want:?}"),
                || (session.hover() == want).then_some(()),
            );
        };
        type_line(&session, r"printf '\033[?1000h'");
        wait_for_hover(Hover::Report);
        type_line(&session, r"printf '\033[?1000l'");
        wait_for_hover(Hover::Text);
    }

    #[test]
    fn command_over_a_url_underlines_it_until_released() {
        let session = spawn_shell();
        session.resize(TEST_SURFACE);
        type_line(&session, "echo https://a.te/x");
        wait_for_line(&session, "https://a.te/x");
        let row = session
            .grid()
            .lines()
            .iter()
            .position(|line| line.trim_end() == "https://a.te/x")
            .unwrap();
        let underlined = |session: &Session| {
            let grid = session.grid();
            let start = row * usize::from(grid.cols);
            grid.cells[start..start + 14]
                .iter()
                .all(|cell| cell.underline == Underline::Single)
        };
        session.pointer(PointerInput {
            mods: LINK_MODS,
            ..pointer_at(PointerPhase::Move, 3, u16::try_from(row).unwrap())
        });
        wait_until(
            Duration::from_secs(15),
            || "the link was never underlined".to_owned(),
            || underlined(&session).then_some(()),
        );
        session.modifiers(key::Mods::empty());
        wait_until(
            Duration::from_secs(15),
            || "the underline never cleared".to_owned(),
            || (!underlined(&session)).then_some(()),
        );
    }

    #[test]
    fn command_finds_the_link_under_a_pointer_whose_moves_went_unsent() {
        let session = spawn_shell();
        session.resize(TEST_SURFACE);
        type_line(&session, "clear; echo https://a.te/x");
        wait_for_line(&session, "https://a.te/x");
        let row = session
            .grid()
            .lines()
            .iter()
            .position(|line| line.trim_end() == "https://a.te/x")
            .unwrap();
        session.modifiers(LINK_MODS);
        let at = pointer_at(PointerPhase::Move, 3, u16::try_from(row).unwrap());
        session.place_pointer(at.x, at.y);
        wait_until(
            Duration::from_secs(15),
            || "the link was never found".to_owned(),
            || (session.hover() == Hover::Link).then_some(()),
        );
    }

    #[test]
    fn hiding_a_session_clears_its_link_hover() {
        let session = spawn_shell();
        session.resize(TEST_SURFACE);
        type_line(&session, "echo https://a.te/x");
        wait_for_line(&session, "https://a.te/x");
        let row = session
            .grid()
            .lines()
            .iter()
            .position(|line| line.trim_end() == "https://a.te/x")
            .unwrap();
        session.pointer(PointerInput {
            mods: LINK_MODS,
            ..pointer_at(PointerPhase::Move, 3, u16::try_from(row).unwrap())
        });
        let wait_for_hover = |want: Hover| {
            wait_until(
                Duration::from_secs(15),
                || format!("hover never became {want:?}"),
                || (session.hover() == want).then_some(()),
            );
        };
        wait_for_hover(Hover::Link);
        session.set_visibility(Visibility::Hidden);
        wait_for_hover(Hover::Text);
    }

    fn wait_for_scrollbar(session: &Session, want: &str, shown: impl Fn(Scrollbar) -> bool) {
        wait_until(
            Duration::from_secs(5),
            || format!("scrollbar never {want}: {:?}", session.grid().scrollbar),
            || session.grid().scrollbar.filter(|bar| shown(*bar)),
        );
    }

    #[test]
    fn hiding_a_session_releases_its_scrollbar_hover() {
        let session = shell_with_history();
        session.hover_scrollbar(true);
        wait_for_scrollbar(&session, "widened", |bar| bar.wide);
        session.set_visibility(Visibility::Listed);
        session.set_visibility(Visibility::Shown);
        wait_for_scrollbar(&session, "narrowed", |bar| !bar.wide);
    }

    #[test]
    fn hiding_a_session_ends_its_scrollbar_drag() {
        let session = shell_with_history();
        session.drag_scrollbar(PointerPhase::Press, 10.0);
        wait_for_scrollbar(&session, "widened", |bar| bar.wide);
        session.set_visibility(Visibility::Listed);
        session.set_visibility(Visibility::Shown);
        wait_for_scrollbar(&session, "narrowed", |bar| !bar.wide);
    }

    #[test]
    fn a_settled_resize_leaves_the_scrollbar_hidden() {
        let session = spawn_shell();
        session.resize(TEST_SURFACE);
        // Lines that wrap, so the reflow moves the viewport through the scrollback.
        type_line(&session, "printf '%060d\\n' $(seq 30)");
        wait_for_scrollbar(&session, "long", |bar| bar.total > 90);
        session.resize(Surface {
            cols: 60,
            ..TEST_SURFACE
        });
        wait_until(
            Duration::from_secs(5),
            || "the resize never applied".to_owned(),
            || (session.grid().cols == 60).then_some(()),
        );
        thread::sleep(FRAME * 4);
        assert_eq!(session.grid().scrollbar.map(|bar| bar.opacity), Some(0.0));
    }

    #[test]
    fn a_wheel_past_the_bottom_still_flashes_the_scrollbar() {
        let session = shell_with_history();
        session.wheel(wheel_by(-60.0));
        wait_for_scrollbar(&session, "shown", |bar| bar.opacity > 0.0);
    }

    #[test]
    fn a_hidden_flood_leaves_another_session_responsive() {
        let flood = spawn_shell();
        flood.set_visibility(Visibility::Hidden);
        type_line(&flood, "yes");
        thread::sleep(Duration::from_millis(500));
        let generation = flood.grid().generation;
        let typing = spawn_shell();
        type_line(&typing, "echo still-responsive");
        wait_for_line(&typing, "still-responsive");
        assert_eq!(flood.grid().generation, generation);
    }

    #[test]
    fn a_program_title_comes_back_to_the_ui() {
        let session = spawn_shell();
        type_line(&session, "printf '\\033]2;benches-title\\007'; sleep 5");
        wait_until(
            Duration::from_secs(15),
            || "the title never arrived".to_owned(),
            || match session.next_event() {
                Some(Event::Title(title)) if title == "benches-title" => Some(()),
                _ => None,
            },
        );
    }

    #[test]
    fn a_repeated_title_is_sent_once() {
        let session = spawn_shell();
        type_line(
            &session,
            "printf '\\033]2;same\\007'; sleep 0.2; printf '\\033]2;same\\007'; sleep 0.2; printf '\\033]2;done\\007'",
        );
        let mut titles = Vec::new();
        wait_until(
            Duration::from_secs(15),
            || "the last title never arrived".to_owned(),
            || {
                while let Some(event) = session.next_event() {
                    if let Event::Title(title) = event {
                        titles.push(title);
                    }
                }
                titles.contains(&"done".to_owned()).then_some(())
            },
        );
        assert_eq!(titles.iter().filter(|title| *title == "same").count(), 1);
    }

    #[test]
    fn resizing_during_a_render_hold_survives() {
        let session = spawn_shell();
        // The hold starts after the line shows, and the resize lands before it times out.
        type_line(
            &session,
            "echo held-resize; sleep 0.3; printf '\\033[?2026h'; sleep 30",
        );
        wait_for_line(&session, "held-resize");
        thread::sleep(Duration::from_millis(600));
        session.resize(Surface {
            cols: 33,
            ..TEST_SURFACE
        });
        wait_until(
            Duration::from_secs(5),
            || format!("cols: {}", session.grid().cols),
            || (session.grid().cols == 33).then_some(()),
        );
    }

    fn wait_for_exit(session: &Session) -> ExitStatus {
        wait_until(
            Duration::from_secs(15),
            || "the process never exited".to_owned(),
            || match session.next_event() {
                Some(Event::Exited(status)) => Some(status),
                _ => None,
            },
        )
    }

    #[test]
    fn an_exit_status_comes_back_to_the_ui() {
        let session = Session::spawn(
            Some("sh -c 'exit 3'"),
            Path::new("/tmp"),
            &default_config(),
            true,
            Arc::new(|| {}),
        )
        .unwrap();
        assert_eq!(wait_for_exit(&session).code(), Some(3));
    }

    #[test]
    fn a_command_may_use_shell_syntax() {
        let session = Session::spawn(
            Some("cd /usr && echo a | tr a b; exit 4"),
            Path::new("/tmp"),
            &default_config(),
            true,
            Arc::new(|| {}),
        )
        .unwrap();
        wait_for_line(&session, "b");
        assert_eq!(wait_for_exit(&session).code(), Some(4));
    }

    /// A reaped pid can be reused, so `cwd` would read another process's folder.
    #[test]
    fn exited_and_stopped_sessions_forget_their_pid() {
        let exited = Session::spawn(
            Some("sh -c 'exit 0'"),
            Path::new("/tmp"),
            &default_config(),
            true,
            Arc::new(|| {}),
        )
        .unwrap();
        wait_for_exit(&exited);
        assert_eq!(*exited.pid.lock().unwrap(), None);

        let stopped = Session::spawn(
            Some("sleep 100"),
            Path::new("/tmp"),
            &default_config(),
            true,
            Arc::new(|| {}),
        )
        .unwrap();
        thread::sleep(Duration::from_millis(500));
        stopped.stop();
        wait_for_exit(&stopped);
        assert_eq!(*stopped.pid.lock().unwrap(), None);
    }

    #[test]
    fn the_working_directory_follows_the_shell() {
        let session = spawn_shell();
        assert_eq!(session.cwd(), Path::new("/tmp").canonicalize().ok());
        type_line(&session, "cd /usr/bin");
        wait_until(
            Duration::from_secs(5),
            || format!("cwd is {:?}", session.cwd()),
            || (session.cwd() == Some(PathBuf::from("/usr/bin"))).then_some(()),
        );
        assert_eq!(Session::fixture(Grid::default()).cwd(), None);
    }

    #[test]
    fn programs_see_the_configured_term_program_and_nothing_of_the_terminal_benches_started_in() {
        for (term_program, seen) in [
            (None, "ghostty 1.4.0 unset"),
            (Some("benches"), "benches unset unset"),
        ] {
            let mut config = default_config();
            if let Some(term_program) = term_program {
                config.term_program = term_program.to_owned();
            }
            let session = spawn_ready(&config);
            type_line(
                &session,
                "echo \"is $TERM_PROGRAM ${TERM_PROGRAM_VERSION-unset} ${OSC7577_TOKEN-unset}\"",
            );
            wait_for_line(&session, &format!("is {seen}"));
        }
    }

    #[test]
    fn a_program_registers_a_glyph_changes_it_and_clears_it() {
        let session = spawn_shell();
        let send =
            |message: &str| type_line(&session, &format!("printf '\\033_25a1;{message}\\033\\\\'"));
        let registered = |want: Option<u32>| {
            let width = || (session.grid().glyphs.get(&'\u{100000}')).map(|glyph| glyph.width);
            wait_until(
                Duration::from_secs(5),
                || format!("the glyph's width is {:?}, not {want:?}", width()),
                || (width() == want).then_some(()),
            );
        };
        let icon = "fmt=vg;vb=0,0,9,9;fill=nonzero,fg:M0 0H9V9z";
        send(&format!("r;cp=100000;reply=0;{icon}"));
        registered(Some(1));
        send(&format!("r;cp=100000;reply=0;width=2;{icon}"));
        registered(Some(2));
        send("c;reply=0");
        registered(None);
    }

    #[test]
    fn command_click_opens_a_file_in_the_shells_directory_and_shift_previews_it() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        std::fs::write(root.join("app.rs"), "").unwrap();
        let session = spawn_shell();
        session.resize(TEST_SURFACE);
        type_line(&session, &format!("cd '{}'", root.display()));
        // `cat` holds back the prompt, which a long hostname makes tall enough to scroll the name away.
        type_line(&session, "clear; echo app.rs:7; cat");
        wait_for_line(&session, "app.rs:7");
        let lines = session.grid().lines();
        let row = (lines.iter()).position(|line| line.trim_end() == "app.rs:7");
        let click = |mods| {
            session.pointer(PointerInput {
                mods,
                ..pointer_at(PointerPhase::Press, 3, row.unwrap() as u16)
            });
            wait_until(
                Duration::from_secs(15),
                || "the file was never opened".to_owned(),
                || match session.next_event() {
                    Some(Event::OpenFile {
                        path,
                        line,
                        preview,
                    }) => Some((path, line, preview)),
                    _ => None,
                },
            )
        };
        let file = root.join("app.rs");
        assert_eq!(click(LINK_MODS), (file.clone(), Some(7), false));
        assert_eq!(
            click(LINK_MODS | libghostty_vt::key::Mods::SHIFT),
            (file, Some(7), true)
        );
    }

    #[test]
    fn the_reported_directory_wins_over_the_process_directory() {
        let Some(fish) = installed("fish") else {
            return;
        };
        let session = spawn_ready(&Config {
            shell: fish,
            ..default_config()
        });
        // Fish reports the symlink `/tmp`, where the process's directory reads `/private/tmp`.
        type_line(&session, "cd /tmp");
        wait_until(
            Duration::from_secs(15),
            || format!("cwd is {:?}", session.cwd()),
            || (session.cwd() == Some(PathBuf::from("/tmp"))).then_some(()),
        );
    }

    #[test]
    fn stopping_ends_the_process_and_keeps_the_session() {
        let session = Session::spawn(
            Some("sleep 100"),
            Path::new("/tmp"),
            &default_config(),
            true,
            Arc::new(|| {}),
        )
        .unwrap();
        thread::sleep(Duration::from_millis(500));
        session.stop();
        assert!(!wait_for_exit(&session).success());
        wait_for_line(&session, "[process exited]");
    }

    fn wait_for_alert(session: &Session) {
        wait_until(
            Duration::from_secs(15),
            || "no alert while unseen".to_owned(),
            || (session.attention() == Attention::Alert).then_some(()),
        );
    }

    #[test]
    fn an_unseen_session_raises_attention_until_shown() {
        let session = spawn_shell();
        session.set_visibility(Visibility::Listed);
        type_line(&session, "printf '\\a'");
        wait_for_alert(&session);
        session.set_visibility(Visibility::Shown);
        assert_eq!(session.attention(), Attention::None);
        type_line(&session, "printf '\\a'; echo shown");
        wait_for_line(&session, "shown");
        assert_eq!(session.attention(), Attention::None);
        session.set_visibility(Visibility::Hidden);
        type_line(&session, "printf '\\a'");
        wait_for_alert(&session);
    }

    fn finished_events(session: &Session, count: usize) -> Vec<bool> {
        let mut failures = Vec::new();
        wait_until(
            Duration::from_secs(15),
            || format!("fewer than {count} commands finished"),
            || {
                while let Some(event) = session.next_event() {
                    if let Event::CommandFinished { failed } = event {
                        failures.push(failed);
                    }
                }
                (failures.len() >= count).then(|| failures.clone())
            },
        )
    }

    fn spawn_with_threshold(threshold: Duration) -> Session {
        spawn_ready(&Config {
            command_finish_after: Some(threshold),
            ..default_config()
        })
    }

    // Marks are doubled, as when a shell and its integration both emit them.
    const SLOW_FAILURE: &str = "printf '\\033]133;C\\007\\033]133;C\\007'; sleep 0.4; \
                                printf '\\033]133;D;1\\007\\033]133;D;1\\007'";

    #[test]
    fn a_long_command_finishing_out_of_sight_raises_attention_once() {
        let session = spawn_with_threshold(Duration::from_millis(200));
        session.set_visibility(Visibility::Hidden);
        type_line(&session, SLOW_FAILURE);
        wait_for_alert(&session);
        assert_eq!(finished_events(&session, 1), [true]);
        assert_eq!(notify_events(&session), []);
    }

    #[test]
    fn configure_changes_when_a_running_session_counts_a_command_as_long() {
        let session = spawn_with_threshold(Duration::from_secs(3600));
        session.configure(
            &Config {
                command_finish_after: Some(Duration::from_millis(200)),
                ..default_config()
            },
            true,
        );
        session.set_visibility(Visibility::Hidden);
        type_line(&session, SLOW_FAILURE);
        wait_for_alert(&session);
    }

    #[test]
    fn configure_recolours_an_idle_session() {
        let session = spawn_shell();
        type_line(&session, "echo ready");
        wait_for_line(&session, "ready");
        let background = Rgb { r: 1, g: 2, b: 3 };
        session.configure(
            &Config {
                themes: Themes {
                    dark: Theme {
                        background,
                        ..Theme::default()
                    },
                    ..Themes::default()
                },
                ..default_config()
            },
            true,
        );
        wait_until(
            Duration::from_secs(15),
            || format!("background is still {:?}", session.grid().bg),
            || (session.grid().bg == [1, 2, 3]).then_some(()),
        );
    }

    #[test]
    fn a_quick_command_finishing_out_of_sight_leaves_no_mark() {
        let session = spawn_with_threshold(Duration::from_secs(3600));
        session.set_visibility(Visibility::Listed);
        type_line(&session, SLOW_FAILURE);
        assert_eq!(finished_events(&session, 1), [true]);
        assert_eq!(session.attention(), Attention::None);
    }

    #[test]
    fn a_long_command_in_a_shown_tab_leaves_no_mark() {
        let session = spawn_with_threshold(Duration::from_millis(200));
        type_line(&session, SLOW_FAILURE);
        assert_eq!(finished_events(&session, 1), [true]);
        assert_eq!(session.attention(), Attention::None);
    }

    #[test]
    fn an_alert_landing_as_the_session_is_shown_leaves_no_dot() {
        let session = Session::fixture(Grid::default());
        session.set_visibility(Visibility::Listed);
        session.alert();
        assert_eq!(session.attention(), Attention::Alert);
        // The actor may raise the flag before it handles the visibility change.
        session.set_visibility(Visibility::Shown);
        session.alert();
        assert_eq!(session.attention(), Attention::None);
    }

    fn notify_events(session: &Session) -> Vec<(String, String)> {
        std::iter::from_fn(|| session.next_event())
            .filter_map(|event| match event {
                Event::Notify { title, body } => Some((title, body)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_session_without_keys_notifies_once_until_it_has_them() {
        let session = spawn_shell();
        session.focus(false);
        type_line(
            &session,
            "printf '\\033]777;notify;Done;Built\\a\\a'; echo one",
        );
        wait_for_line(&session, "one");
        assert_eq!(notify_events(&session), [("Done".into(), "Built".into())]);
        type_line(&session, "printf '\\a'; echo two");
        wait_for_line(&session, "two");
        assert_eq!(notify_events(&session), []);
        session.focus(true);
        type_line(&session, "printf '\\a'; echo three");
        wait_for_line(&session, "three");
        assert_eq!(notify_events(&session), []);
        session.focus(false);
        type_line(&session, "printf '\\a'; echo four");
        wait_for_line(&session, "four");
        assert_eq!(notify_events(&session), [(String::new(), String::new())]);
    }

    fn progress_events(session: &Session) -> Vec<Option<Progress>> {
        std::iter::from_fn(|| session.next_event())
            .filter_map(|event| match event {
                Event::Progress(progress) => Some(progress),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn osc_9_4_progress_comes_back_and_is_removed() {
        let session = spawn_shell();
        let reports = [
            ("1;50", Some((ProgressKind::Normal, 50))),
            ("2;70", Some((ProgressKind::Error, 70))),
            ("3", Some((ProgressKind::Indeterminate, 0))),
            ("4;20", Some((ProgressKind::Paused, 20))),
            ("0", None),
        ];
        for (index, (report, want)) in reports.into_iter().enumerate() {
            type_line(
                &session,
                &format!("printf '\\033]9;4;{report}\\a'; echo step{index}"),
            );
            wait_for_line(&session, &format!("step{index}"));
            let want = want.map(|(kind, percent)| Progress { kind, percent });
            assert_eq!(progress_events(&session), [want]);
        }
    }

    #[test]
    fn repeated_progress_is_sent_once() {
        let session = spawn_shell();
        let report = "printf '\\033]9;4;1;50\\a'";
        type_line(&session, &format!("{report}; echo one"));
        wait_for_line(&session, "one");
        assert_eq!(progress_events(&session).len(), 1);
        type_line(&session, &format!("{report}; echo two"));
        wait_for_line(&session, "two");
        assert_eq!(progress_events(&session), []);
    }

    #[test]
    fn stale_progress_is_dropped() {
        let session = spawn_shell();
        type_line(&session, "printf '\\033]9;4;1;50\\a'");
        wait_until(
            Duration::from_secs(15),
            || "the progress never went stale".to_owned(),
            || {
                std::iter::from_fn(|| session.next_event())
                    .any(|event| matches!(event, Event::Progress(None)))
                    .then_some(())
            },
        );
    }

    #[test]
    fn progress_ends_when_the_process_exits() {
        let session = spawn_shell();
        type_line(&session, "printf '\\033]9;4;1;50\\a'; exit");
        let mut events = Vec::new();
        wait_until(
            Duration::from_secs(15),
            || "the process never exited".to_owned(),
            || {
                while let Some(event) = session.next_event() {
                    match event {
                        Event::Progress(progress) => events.push(progress),
                        Event::Exited(_) => return Some(()),
                        _ => {}
                    }
                }
                None
            },
        );
        assert_eq!(events.last(), Some(&None));
    }

    #[test]
    fn a_program_state_ends_when_the_process_exits() {
        let session = spawn_shell();
        type_line(&session, "printf '\\033]7501;state=working\\a'; exit");
        let mut states = Vec::new();
        wait_until(
            Duration::from_secs(15),
            || "the process never exited".to_owned(),
            || {
                while let Some(event) = session.next_event() {
                    match event {
                        Event::ProgramState(state) => states.push(state),
                        Event::Exited(_) => return Some(()),
                        _ => {}
                    }
                }
                None
            },
        );
        assert_eq!(states, [Some(ProgramState::Working), None]);
    }

    #[test]
    fn a_status_query_is_answered() {
        let session = spawn_shell();
        type_line(&session, "printf '\\033]7501;?\\033\\\\'; cat -v");
        type_line(&session, "end");
        wait_until(
            Duration::from_secs(15),
            || format!("no reply: {:#?}", session.grid().lines()),
            // Joined, as "end" can land before the reply and wrap it onto the next row.
            || {
                session
                    .grid()
                    .lines()
                    .concat()
                    .contains(
                        "7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth",
                    )
                    .then_some(())
            },
        );
    }

    #[test]
    fn a_blocked_program_alerts_and_notifies_once_until_seen() {
        let session = spawn_shell();
        session.focus(false);
        session.set_visibility(Visibility::Listed);
        type_line(
            &session,
            "printf '\\033]7501;state=blocked:kind=permission\\033\\\\'",
        );
        wait_for_alert(&session);
        // The actor raises the alert before it queues the notification.
        let notified = wait_until(
            Duration::from_secs(15),
            || "no notification".to_owned(),
            || Some(notify_events(&session)).filter(|events| !events.is_empty()),
        );
        assert_eq!(notified, [(String::new(), "Needs permission".into())]);
        type_line(
            &session,
            "printf '\\a\\033]7501;state=blocked:kind=question\\033\\\\'; echo two",
        );
        session.set_visibility(Visibility::Shown);
        wait_for_line(&session, "two");
        assert_eq!(notify_events(&session), []);
    }

    #[test]
    fn a_blocked_prompt_with_an_osc_notification_notifies_once() {
        let session = spawn_shell();
        session.focus(false);
        type_line(
            &session,
            "printf '\\033]777;notify;Claude;Allow edit?\\a\\033]7501;state=blocked:kind=permission\\033\\\\'; echo one",
        );
        wait_for_line(&session, "one");
        assert_eq!(
            notify_events(&session),
            [("Claude".into(), "Allow edit?".into())]
        );
    }

    #[test]
    fn other_program_states_do_not_alert() {
        let session = spawn_shell();
        session.focus(false);
        session.set_visibility(Visibility::Listed);
        type_line(
            &session,
            "printf '\\033]7501;state=working\\a'; printf '\\033]7501;state=done\\a'; echo one",
        );
        session.set_visibility(Visibility::Shown);
        wait_for_line(&session, "one");
        assert_eq!(notify_events(&session), []);
    }

    #[test]
    fn sessions_have_distinct_ids() {
        let first = Session::fixture(Grid::default());
        let second = Session::fixture(Grid::default());
        assert_ne!(first.id(), second.id());
    }

    #[test]
    fn a_shell_is_busy_only_while_a_program_runs_in_the_foreground() {
        let session = spawn_shell();
        wait_for_busy(&session, false);
        type_line(&session, "sleep 5");
        wait_for_busy(&session, true);
        // The shell's child has the shell's name until it runs the program.
        wait_until(
            Duration::from_secs(5),
            || format!("the program is {:?}", session.program_name()),
            || (session.program_name()? == "sleep").then_some(()),
        );
    }

    /// Drops `session` and waits until its actor has ended the process.
    fn drop_and_wait(session: Session) {
        let finished = session.finished();
        drop(session);
        assert!(matches!(
            finished.recv_timeout(Duration::from_secs(5)),
            Err(crossbeam_channel::RecvTimeoutError::Disconnected)
        ));
    }

    #[test]
    fn a_dropped_session_reports_finished_once_its_process_is_gone() {
        let session = Session::spawn(
            Some("sleep 100"),
            Path::new("/tmp"),
            &default_config(),
            true,
            Arc::new(|| {}),
        )
        .unwrap();
        let pid = session.pid.lock().unwrap().unwrap();
        drop_and_wait(session);
        let alive = nix::sys::signal::kill(Pid::from_raw(pid), None);
        assert_eq!(alive, Err(Errno::ESRCH));
    }

    /// Whether a process runs exactly `command`, not just a shell with it in its arguments.
    fn pgrep(command: &str) -> bool {
        Command::new("pgrep")
            .args(["-fx", command])
            .output()
            .map(|output| !output.stdout.is_empty())
            .unwrap()
    }

    /// A `sleep` that no other test process runs, as another worktree's tests may run alongside.
    fn unique_sleep(seconds: u32) -> String {
        format!("sleep {seconds}.{}", std::process::id())
    }

    /// Waits until a process running exactly `command` is `running` or not. A killed process can
    /// still be listed for a moment after the signal is sent.
    fn wait_for_process(command: &str, running: bool) {
        wait_until(
            Duration::from_secs(15),
            || {
                let state = if running { "never started" } else { "survived" };
                format!("“{command}” {state}")
            },
            || (pgrep(command) == running).then_some(()),
        );
    }

    #[test]
    fn a_dropped_session_takes_its_command_with_it() {
        let sleep = unique_sleep(4243);
        let session = Session::spawn(
            Some(&sleep),
            Path::new("/tmp"),
            &default_config(),
            true,
            Arc::new(|| {}),
        )
        .unwrap();
        wait_for_process(&sleep, true);
        drop_and_wait(session);
        wait_for_process(&sleep, false);
    }

    #[test]
    fn a_tab_inherits_no_descriptor_left_open_on_exec() {
        use std::os::fd::{FromRawFd, OwnedFd};
        // Not `sh`, which on macOS starts the real shell with nothing but stdio.
        let Some(bash) = installed("bash") else {
            return;
        };
        let file = tempfile::tempfile().unwrap();
        // A copy without close-on-exec, as a pipe another thread is making briefly is, numbered
        // above any the shell opens itself.
        // SAFETY: `F_DUPFD` only copies a descriptor this test owns.
        let copy = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_DUPFD, 200) };
        assert!(copy >= 200);
        // SAFETY: `copy` is new and nothing else owns it.
        let _copy = unsafe { OwnedFd::from_raw_fd(copy) };
        let listing = tempfile::tempdir().unwrap();
        let listed = listing.path().join("fds");
        let command = format!(
            "ls /dev/fd > '{0}.part' && mv '{0}.part' '{0}'",
            listed.display()
        );
        let _session = Session::spawn(
            Some(&command),
            Path::new("/tmp"),
            &Config {
                shell: bash,
                ..default_config()
            },
            true,
            Arc::new(|| {}),
        )
        .unwrap();
        let open = wait_until(
            Duration::from_secs(15),
            || "the descriptors were never listed".to_owned(),
            || std::fs::read_to_string(&listed).ok(),
        );
        assert!(
            !open
                .split_whitespace()
                .any(|descriptor| descriptor == copy.to_string()),
            "{copy} is open in the tab: {open}"
        );
    }

    /// Set in the copy of the test binary that runs with SIGINT ignored.
    const SIGINT_IGNORED: &str = "BENCHES_TEST_SIGINT_IGNORED";

    #[test]
    fn a_command_can_be_interrupted_though_benches_started_ignoring_sigint() {
        if std::env::var_os(SIGINT_IGNORED).is_none() {
            // A copy of this binary, as a disposition is process-wide, and ignoring SIGINT is
            // how a script's background job starts.
            let name = "session::tests::a_command_can_be_interrupted_though_benches_started_ignoring_sigint";
            let mut copy = Command::new(std::env::current_exe().unwrap());
            copy.args(["--exact", name]).env(SIGINT_IGNORED, "1");
            // SAFETY: `signal` is async-signal-safe.
            unsafe {
                copy.pre_exec(|| {
                    signal(Signal::SIGINT, SigHandler::SigIgn)?;
                    Ok(())
                });
            }
            let output = copy.output().unwrap();
            let printed = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success(), "{printed}");
            assert!(printed.contains("1 passed"), "{printed}");
            return;
        }
        let sleep = unique_sleep(4244);
        let _session = Session::spawn(
            Some(&sleep),
            Path::new("/tmp"),
            &default_config(),
            true,
            Arc::new(|| {}),
        )
        .unwrap();
        wait_for_process(&sleep, true);
        let interrupted = Command::new("pkill")
            .args(["-INT", "-fx", &sleep])
            .status()
            .unwrap();
        assert!(interrupted.success());
        wait_for_process(&sleep, false);
    }

    #[test]
    fn a_background_job_ends_with_its_dropped_shell() {
        // The job has its own process group, so it only hears the hangup when the shell passes
        // it on, as bash and zsh do and dash, Ubuntu's `sh`, doesn't.
        let Some(bash) = installed("bash") else {
            return;
        };
        let session = spawn_ready(&Config {
            shell: bash,
            ..default_config()
        });
        let sleep = unique_sleep(4242);
        type_line(&session, &format!("{sleep} & echo started"));
        wait_for_line(&session, "started");
        wait_for_process(&sleep, true);
        drop_and_wait(session);
        wait_for_process(&sleep, false);
    }

    #[test]
    fn children_get_the_users_utf8_locale_only_when_the_app_has_none() {
        let unset = |_: &str| None;
        let locale = |system: Option<&str>| missing_locale(unset, || system.map(str::to_owned));
        // A minimal Linux has no locale but C installed.
        let installed = ["en_GB", "en_US"]
            .into_iter()
            .find(|language| locale_exists(&format!("{language}.UTF-8")));
        if let Some(language) = installed {
            let want = Some(format!("{language}.UTF-8"));
            assert_eq!(locale(Some(language)), want);
            assert_eq!(locale(Some(&format!("{language}@rg=zazzzz"))), want);
        }
        assert_eq!(locale(Some("xx_YY")).as_deref(), Some(FALLBACK_LOCALE));
        assert_eq!(locale(None).as_deref(), Some(FALLBACK_LOCALE));
        for set in ["LANG", "LC_ALL", "LC_CTYPE"] {
            let lookup = |name: &str| (name == set).then(|| "de_DE.UTF-8".into());
            let system = || unreachable!("the system locale is read with {set} set");
            assert_eq!(missing_locale(lookup, system), None, "{set} is set");
        }
    }

    #[test]
    fn child_programs_see_the_launch_shell() {
        let session = spawn_shell();
        type_line(&session, "echo $SHELL");
        wait_for_line(&session, &default_config().shell.to_string_lossy());
    }

    #[test]
    fn a_real_process_reaches_the_grid_and_takes_keys() {
        let session = spawn_shell();
        type_line(&session, "echo benches-42");
        wait_for_line(&session, "benches-42");
    }

    #[test]
    fn a_shell_gets_an_answer_to_a_device_attributes_query() {
        let session = spawn_shell();
        type_line(
            &session,
            r#"sh -c "stty raw -echo; printf '\\033[c'; r=\$(dd bs=1 count=12 2>/dev/null); stty sane; echo reply:\${r#?}""#,
        );
        wait_for_line(&session, "reply:[?62;22;52c");
    }

    #[test]
    fn a_program_asking_for_scheme_changes_hears_of_a_light_theme() {
        let session = spawn_shell();
        type_line(
            &session,
            r#"sh -c "stty raw -echo; printf '\\033[?2031harmed\\r\\n'; r=\$(dd bs=1 count=9 2>/dev/null); stty sane; echo report:\${r#?}""#,
        );
        wait_for_line(&session, "armed");
        let light = Theme {
            background: Rgb {
                r: 0xf0,
                g: 0xf0,
                b: 0xf0,
            },
            ..Theme::default()
        };
        session.configure(
            &Config {
                themes: Themes {
                    light,
                    ..Themes::default()
                },
                ..default_config()
            },
            false,
        );
        wait_for_line(&session, "report:[?997;2n");
    }

    #[test]
    fn ctrl_c_interrupts_the_foreground_process() {
        let session = spawn_shell();
        let sleep = unique_sleep(4343);
        type_line(&session, &format!("echo started; {sleep} && echo slept"));
        wait_for_line(&session, "started");
        wait_for_busy(&session, true);
        let ctrl_c = crate::input::map_text(
            "c",
            rune::Mods {
                ctrl: true,
                ..rune::Mods::default()
            },
            Some(rune::PhysicalKeyCode::KeyC),
            Some('c'),
        );
        let sleeping = || pgrep(&sleep);
        // `sleep` holds the terminal before it resets its signal handling, so an early ^C is lost.
        // Resend only after the previous one has had time to take effect.
        wait_until(
            Duration::from_secs(15),
            || "sleep was never interrupted".to_owned(),
            || {
                if !sleeping() {
                    return Some(());
                }
                session.key(ctrl_c.clone());
                let settled = Instant::now() + Duration::from_secs(1);
                while sleeping() && Instant::now() < settled {
                    thread::sleep(Duration::from_millis(20));
                }
                None
            },
        );
        wait_for_busy(&session, false);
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
        session.key(crate::input::map_text(
            "echo stale",
            rune::Mods::default(),
            None,
            None,
        ));
        let cmd = rune::Mods {
            cmd: true,
            logo: true,
            ..rune::Mods::default()
        };
        session.key(
            crate::input::line_editing(
                &rune::KeyEvent {
                    key: rune::Key::Backspace,
                    mods: cmd,
                },
                rune::KeyPlatform::Mac,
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
